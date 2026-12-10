//! Rule `blocking`: the callers of the blocking helpers take the `&saman::Blocking` token (docs/develop/standards/
//! concurrency.md, "The `&Blocking` token"). The compiler drives it, after a helper's signature gained the token:
//! - E0061 ("this function takes N arguments but N-1 were supplied") at a call of a helper:
//!   - in `async` code the call becomes the callee's async form, awaited (`write(p, t)` becomes
//!     `write_async(p, t).await`), only when the form is proven ([`form`]): beside the callee's own definition (the
//!     one rustc's note "defined here" points at), and reachable from the call as written. It never guesses by name.
//!     Else a function of our own runs on the
//!     blocking class of the helpers it reaches (`saman::blocking::FS.run("load", move |b| load(b, p)).await?`, for a
//!     call followed by `?`, in an async function whose error converts from `villa::Error`, capturing no borrow);
//!     else the site is reported ([`class`]). The fixer never writes a name that does not exist;
//!   - in sync code with a token in scope (a parameter or a closure's parameter) the token is passed: `write(b, p, t)`;
//!   - in a sync function with no token the function gets the parameter `b: &saman::Blocking` and passes it; its own
//!     callers then report E0061 in the next round, so the token goes up the call graph to a root;
//!   - a method of a trait (in `impl Trait for T`, or a trait's default body) is one unit: the trait's declaration and
//!     every impl of the method in the run's packages take the parameter in the same group (`_b` where it is not used
//!     yet, `b` in a declaration without a body), so the group applies whole or is reverted whole; never an impl alone.
//!     No single declaration in the workspace (a foreign trait, two traits of one name): the site is reported;
//!   - a path-form call of a method (`Git::blobs(self, root, paths)`) takes the token after its receiver; an
//!     associated function (`Settings::open(files, link)`) takes it first. The compiler's note on the callee says
//!     which ("method defined here"); a type of the same name elsewhere never decides it;
//!   - a token put before arguments that go on on the next line is followed by `,` alone, never by a blank at a line's
//!     end;
//!   - the token's name is `b`, or the first free of `b2`, `b3`, … where a parameter or a binding already uses `b`;
//!   - a closure's first parameter is the token only when it has the token's type, the compiler named its callee as
//!     one that gives the token (E0593 in the same check), or it has a token's name (`b`, `b2`, `_b`, …); any other
//!     (`.map(|p| …)`) is never passed as the token;
//!   - a root (a `main` that returns nothing, a `#[test]` that returns nothing) has its body wrapped in `saman::entry`;
//! - E0593 ("closure is expected to take 1 argument, but it takes 0"), at a closure given to `saman::spawn_thread`,
//!   `spawn_blocking`, `block_in_place` or `Class::run`: the closure takes `_b`. A call inside it that needs the token
//!   then names it `b`.
//!
//! What it cannot decide it reports: a root that returns a value, a sync closure in async code, a call with more than
//! the token missing.

use std::ops::Range;
use std::path::Path;

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Attribute, Expr, ExprCall, ExprClosure, ExprMethodCall, FnArg, Pat, ReturnType, Signature, Type,
};

use super::super::span::Lines;
use super::super::{Diag, Edit, Outcome, Rule, Tree};

mod class;
mod form;
mod unblock;

pub use unblock::Unblock;

/// Where the token type lives for the code that the rule writes.
const TOKEN_TYPE: &str = "saman::Blocking";

/// Whether NAME is one the fixer gives the token: `b`, `b2`, `b3`, … with or without a leading `_`.
fn is_token_name(name: &str) -> bool {
    let name = name.strip_prefix('_').unwrap_or(name);
    name.strip_prefix('b')
        .is_some_and(|n| n.is_empty() || n.chars().all(|c| c.is_ascii_digit()))
}

/// The names that SIG's parameters and BODY's bindings use (closure parameters too).
fn bound_names(sig: &Signature, body: Option<&syn::Block>) -> Vec<String> {
    struct Names(Vec<String>);
    impl<'ast> Visit<'ast> for Names {
        fn visit_pat_ident(&mut self, p: &'ast syn::PatIdent) {
            self.0.push(p.ident.to_string());
            visit::visit_pat_ident(self, p);
        }
    }
    let mut n = Names(Vec::new());
    for input in &sig.inputs {
        n.visit_fn_arg(input);
    }
    if let Some(body) = body {
        n.visit_block(body);
    }
    n.0
}

/// The token's name in a function whose names are TAKEN: `b`, else the first free of `b2`, `b3`, …
fn free_name(taken: &[String]) -> String {
    let free = |n: &str| {
        !taken
            .iter()
            .any(|t| t == n || t.strip_prefix('_') == Some(n))
    };
    let mut i = 1;
    loop {
        let name = if i == 1 {
            "b".to_string()
        } else {
            format!("b{i}")
        };
        if free(&name) {
            return name;
        }
        i += 1;
    }
}

/// The rule.
pub struct Blocking;

impl Rule for Blocking {
    fn name(&self) -> &'static str {
        "blocking"
    }

    fn lints(&self) -> &[&'static str] {
        &["E0061", "E0593"]
    }

    fn clippy_fix(&self) -> bool {
        false
    }

    fn edits(
        &self,
        d: &Diag,
        all: &[Diag],
        file: &syn::File,
        text: &str,
        tree: &Tree<'_>,
    ) -> Outcome {
        let lines = Lines::new(text);
        match d.code.as_str() {
            "E0061" => call_site(d, all, file, &lines, tree),
            "E0593" => closure_arity(d, file, &lines),
            _ => Outcome::Skip,
        }
    }

    fn inactive_sites(&self, source: &str) -> Vec<usize> {
        [
            "eitri::",
            "draugr::run",
            ".output()",
            ".status()",
            "call_sync(",
        ]
        .iter()
        .flat_map(|n| source.match_indices(n).map(|(i, _)| i))
        .filter(|&at| lacks_token(source, at))
        .collect()
    }
}

/// Whether the call at AT in SOURCE (code this target does not compile, so read as text) lacks the token: a call of a
/// helper that takes it (an `eitri::fs` function but its async forms, `draugr::run`, `call_sync`) whose first argument
/// is not a token's name ([`is_token_name`]), or `.output()` or `.status()` with no argument. A helper that takes no
/// token (`eitri::replace_file`) and a path that is not called (`use eitri::fs;`) are no site.
fn lacks_token(source: &str, at: usize) -> bool {
    let rest = &source[at..];
    let path_end = rest
        .find(|c: char| !(c.is_alphanumeric() || c == '_' || c == ':' || c == '.'))
        .unwrap_or(rest.len());
    let path = &rest[..path_end];
    let takes_token = match path {
        ".output" | ".status" | "call_sync" | "draugr::run" => true,
        p => p.strip_prefix("eitri::fs::").is_some_and(|name| {
            !name.is_empty() && !name.contains(':') && !name.ends_with("_async")
        }),
    };
    let Some(args) = rest[path_end..].strip_prefix('(') else {
        return false;
    };
    let mut depth = 0usize;
    let first_end = args
        .char_indices()
        .find(|&(_, c)| match c {
            '(' | '[' | '{' => {
                depth += 1;
                false
            }
            ')' | ']' | '}' if depth > 0 => {
                depth -= 1;
                false
            }
            ')' | ',' => depth == 0,
            _ => false,
        })
        .map_or(args.len(), |(i, _)| i);
    let first = args[..first_end].trim();
    takes_token && !is_token_name(first)
}

/// The async form's name where it is not `NAME_async`.
fn async_name(name: &str) -> String {
    match name {
        "call_sync" => "call".into(),
        "identify_blocking" => "identify".into(),
        "known_blocking" => "known".into(),
        "holding_blocking" => "holding".into(),
        other => format!("{other}_async"),
    }
}

/// The two numbers of "this function takes N arguments but M arguments were supplied".
fn arities(message: &str) -> Option<(usize, usize)> {
    let words: Vec<&str> = message.split_whitespace().collect();
    let after = |key: &str| {
        let i = words.iter().position(|w| *w == key)?;
        words.get(i + 1)?.parse::<usize>().ok()
    };
    Some((after("takes")?, after("but")?))
}

/// What a frame of the enclosing code gives the rule.
#[derive(Clone, Debug)]
enum Frame {
    Fn(FnInfo),
    Closure(ClosureInfo),
    Async,
}

#[derive(Clone, Debug)]
struct FnInfo {
    is_async: bool,
    is_test: bool,
    is_main: bool,
    returns_unit: bool,
    /// The name of a `&Blocking` parameter, and the bytes of that name.
    token: Option<(String, Range<usize>)>,
    /// The trait whose method this is (`impl Trait for T`, or the trait's own body), by its last path segment, and the
    /// method's name.
    owner: Option<(String, String)>,
    /// Where `(` of the parameters ends, and where the receiver ends, if it has one.
    open: usize,
    receiver_end: Option<usize>,
    has_inputs: bool,
    /// Where the body's `{` ends and its `}` starts.
    body: Option<(usize, usize)>,
    /// The names its parameters and bindings use: the token takes a free one.
    taken: Vec<String>,
    /// The text of its return type (none: it returns `()`).
    ret: Option<String>,
    /// Its parameters that are borrows (a reference, a type with a lifetime, `impl` or `dyn`), `self` among them for
    /// `&self`: a `'static` closure cannot capture them.
    borrowed: Vec<String>,
}

#[derive(Clone, Debug)]
struct ClosureInfo {
    is_async: bool,
    /// The first parameter's name and the bytes of that name.
    token: Option<(String, Range<usize>)>,
    params: usize,
    /// The closure is an argument of a callee that the compiler resolved to one that gives the token (an E0593 at
    /// the callee in the same check: `saman::spawn_thread`, `Class::run`, ...). A callee of the same name that gives
    /// none (`saman::ui::Watchdog::run`) has no E0593, so a call in its closure takes the token of the code around it.
    token_api: bool,
}

/// A call found at a diagnostic's span.
#[derive(Debug)]
struct Call {
    /// The callee's name, and the bytes of that name.
    name: String,
    name_range: Range<usize>,
    /// Where `(` ends, whether arguments follow, and where the whole call starts and ends.
    open: usize,
    has_args: bool,
    start: usize,
    end: usize,
    /// A path-form call (`Owner::name(first, …)`): the owner (the path's segment before the name), where the first
    /// argument ends, and whether that argument is `self`.
    path_form: Option<(String, usize, bool)>,
    /// A method call (`x.name(…)`): its async form must be a method beside it.
    method_call: bool,
    /// How a plain call names its callee: the segment before the name (`fs` in `eitri::fs::write`), or none for a
    /// bare name (`write`, which must find its form in scope). Empty for a method call.
    qualifier: Option<String>,
}

struct Found {
    call: Call,
    frames: Vec<Frame>,
    /// The call is in a `#[cfg(test)]` module.
    cfg_test: bool,
}

struct Locator<'a> {
    lines: &'a Lines<'a>,
    at: Range<usize>,
    /// Where the check's E0593 diagnostics of this file start: each is at a callee that gives its closure the token.
    token_callees: Vec<usize>,
    stack: Vec<Frame>,
    /// The trait of the `impl Trait for T` or `trait Trait` the visit is in (none: an inherent impl or none).
    traits: Vec<Option<String>>,
    /// Closures that are arguments of a token API, by where their header starts.
    token_closures: Vec<usize>,
    /// Depth of `#[cfg(test)]` modules the visit is in.
    tests: u32,
    found: Option<Found>,
}

fn is_test(attrs: &[Attribute]) -> bool {
    attrs
        .iter()
        .any(|a| a.path().segments.last().is_some_and(|s| s.ident == "test"))
}

fn is_token_type(t: &Type) -> bool {
    match t {
        Type::Reference(r) => is_token_type(&r.elem),
        Type::Path(p) => p
            .path
            .segments
            .last()
            .is_some_and(|s| s.ident == "Blocking"),
        _ => false,
    }
}

/// The `&Blocking` parameter of SIG: its name and where the name is.
fn sig_token(sig: &Signature, lines: &Lines<'_>) -> Option<(String, Range<usize>)> {
    sig.inputs.iter().find_map(|a| match a {
        FnArg::Typed(t) if is_token_type(&t.ty) => match &*t.pat {
            Pat::Ident(i) => Some((i.ident.to_string(), lines.range(i.ident.span()))),
            _ => None,
        },
        _ => None,
    })
}

/// The parameters of SIG that are borrows: `self` for `&self` or `&mut self`, and each named parameter whose type is a
/// reference, holds a lifetime, or is `impl` or `dyn`.
fn borrowed_params(sig: &Signature, lines: &Lines<'_>) -> Vec<String> {
    let text = |at: Range<usize>| lines.text().get(at).unwrap_or_default();
    sig.inputs
        .iter()
        .filter_map(|a| match a {
            FnArg::Receiver(r) => text(lines.range(r.span()))
                .contains('&')
                .then(|| "self".to_string()),
            FnArg::Typed(t) => {
                let ty = text(lines.range(t.ty.span()));
                let borrow = ty.contains('&')
                    || ty.contains('\'')
                    || ty.starts_with("impl ")
                    || ty.contains("dyn ");
                match &*t.pat {
                    Pat::Ident(i) if borrow => Some(i.ident.to_string()),
                    _ => None,
                }
            }
        })
        .collect()
}

/// Where a parameter list takes a new first parameter: where `(` ends, where the receiver ends (if any), and whether
/// it has any parameters.
type Place = (usize, Option<usize>, bool);

/// The [`Place`] of SIG.
fn sig_place(sig: &Signature, lines: &Lines<'_>) -> Place {
    let receiver_end = match sig.inputs.first() {
        Some(FnArg::Receiver(r)) => Some(lines.range(r.span()).end),
        _ => None,
    };
    (
        lines.range(sig.paren_token.span.open()).end,
        receiver_end,
        !sig.inputs.is_empty(),
    )
}

/// What follows a new first item put at AT in TEXT, before the items already there: `, `, or `,` alone where the list
/// goes on on the next line (a blank before a line break is a form that `cargo fmt` refuses when it cannot lay the
/// list out again).
fn list_sep(text: &str, at: usize) -> &'static str {
    let rest = text.get(at..).unwrap_or_default();
    if rest
        .trim_start_matches([' ', '\t'])
        .starts_with(['\n', '\r'])
    {
        ","
    } else {
        ", "
    }
}

/// The edit that gives the function at PLACE (see [`sig_place`]) in FILE, whose text is SOURCE, the token parameter
/// NAME.
fn param_edit(file: &Path, source: &str, place: Place, name: &str) -> Edit {
    let param = format!("{name}: &{TOKEN_TYPE}");
    let (at, text) = match place {
        (_, Some(at), _) => (at, format!(", {param}")),
        (open, None, true) => (open, format!("{param}{}", list_sep(source, open))),
        (open, None, false) => (open, param),
    };
    Edit {
        file: file.to_path_buf(),
        range: at..at,
        text,
    }
}

impl Locator<'_> {
    fn fn_info(&self, sig: &Signature, attrs: &[Attribute], body: Option<&syn::Block>) -> FnInfo {
        let (open, receiver_end, has_inputs) = sig_place(sig, self.lines);
        FnInfo {
            is_async: sig.asyncness.is_some(),
            is_test: is_test(attrs),
            is_main: sig.ident == "main" && self.stack.is_empty(),
            returns_unit: matches!(sig.output, ReturnType::Default),
            token: sig_token(sig, self.lines),
            owner: None,
            open,
            receiver_end,
            has_inputs,
            body: body.map(|b| {
                (
                    self.lines.range(b.brace_token.span.open()).end,
                    self.lines.range(b.brace_token.span.close()).start,
                )
            }),
            taken: bound_names(sig, body),
            ret: match &sig.output {
                ReturnType::Type(_, t) => self
                    .lines
                    .text()
                    .get(self.lines.range(t.span()))
                    .map(str::to_string),
                ReturnType::Default => None,
            },
            borrowed: borrowed_params(sig, self.lines),
        }
    }

    /// [`Locator::fn_info`] for a method of the impl or trait the visit is in.
    fn method_info(
        &self,
        sig: &Signature,
        attrs: &[Attribute],
        body: Option<&syn::Block>,
    ) -> FnInfo {
        let mut info = self.fn_info(sig, attrs, body);
        info.owner = self
            .traits
            .last()
            .cloned()
            .flatten()
            .map(|t| (t, sig.ident.to_string()));
        info
    }

    fn in_fn(&mut self, info: FnInfo, f: impl FnOnce(&mut Self)) {
        self.stack.push(Frame::Fn(info));
        f(self);
        self.stack.pop();
    }

    /// The closure arguments of the callee at CALLEE, when the compiler said that it gives them the token.
    fn mark_token_closures(
        &mut self,
        callee: Range<usize>,
        args: &syn::punctuated::Punctuated<Expr, syn::Token![,]>,
    ) {
        if !self.token_callees.iter().any(|at| callee.contains(at)) {
            return;
        }
        for a in args {
            if let Expr::Closure(c) = a {
                self.token_closures
                    .push(self.lines.range(c.or1_token.spans[0]).start);
            }
        }
    }

    fn hit(&self, name_range: &Range<usize>) -> bool {
        self.at.start >= name_range.start && self.at.end <= name_range.end
    }
}

impl<'ast> Visit<'ast> for Locator<'_> {
    fn visit_item_fn(&mut self, i: &'ast syn::ItemFn) {
        let info = self.fn_info(&i.sig, &i.attrs, Some(&i.block));
        self.in_fn(info, |s| visit::visit_item_fn(s, i));
    }

    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        let test = m.attrs.iter().any(|a| {
            a.path().is_ident("cfg") && a.parse_args::<syn::Ident>().is_ok_and(|i| i == "test")
        });
        self.tests += u32::from(test);
        visit::visit_item_mod(self, m);
        self.tests -= u32::from(test);
    }

    fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
        let name = i
            .trait_
            .as_ref()
            .and_then(|(_, p, _)| p.segments.last())
            .map(|s| s.ident.to_string());
        self.traits.push(name);
        visit::visit_item_impl(self, i);
        self.traits.pop();
    }

    fn visit_item_trait(&mut self, i: &'ast syn::ItemTrait) {
        self.traits.push(Some(i.ident.to_string()));
        visit::visit_item_trait(self, i);
        self.traits.pop();
    }

    fn visit_impl_item_fn(&mut self, i: &'ast syn::ImplItemFn) {
        let info = self.method_info(&i.sig, &i.attrs, Some(&i.block));
        // an item inside the body is in no impl
        self.traits.push(None);
        self.in_fn(info, |s| visit::visit_impl_item_fn(s, i));
        self.traits.pop();
    }

    fn visit_trait_item_fn(&mut self, i: &'ast syn::TraitItemFn) {
        let info = self.method_info(&i.sig, &i.attrs, i.default.as_ref());
        self.traits.push(None);
        self.in_fn(info, |s| visit::visit_trait_item_fn(s, i));
        self.traits.pop();
    }

    /// A closure's first parameter is its token only when the closure says so: the parameter has the token's type,
    /// the compiler named its callee as one that gives the token (E0593 in this check), or it carries the name the
    /// fixer gives the token (`b`, `_b`). Any other parameter (`.map(|p| …)`) is never passed as the token: the call
    /// takes the token from further out.
    fn visit_expr_closure(&mut self, c: &'ast ExprClosure) {
        let header_start = self.lines.range(c.or1_token.spans[0]).start;
        let token_api = self.token_closures.contains(&header_start);
        let token = c.inputs.first().and_then(|p| {
            let (p, typed) = match p {
                Pat::Type(t) => (&*t.pat, is_token_type(&t.ty)),
                p => (p, false),
            };
            match p {
                Pat::Ident(i) if typed || token_api || is_token_name(&i.ident.to_string()) => {
                    Some((i.ident.to_string(), self.lines.range(i.ident.span())))
                }
                _ => None,
            }
        });
        self.stack.push(Frame::Closure(ClosureInfo {
            is_async: c.asyncness.is_some(),
            token,
            params: c.inputs.len(),
            token_api,
        }));
        visit::visit_expr_closure(self, c);
        self.stack.pop();
    }

    /// A macro's arguments, when they read as expressions (`println!`, `format!`, `assert_eq!`, `vec!`): the call a
    /// diagnostic names is often one of them.
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        let parse = syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated;
        if let Ok(args) = m.parse_body_with(parse) {
            for e in &args {
                self.visit_expr(e);
            }
        }
    }

    fn visit_expr_async(&mut self, a: &'ast syn::ExprAsync) {
        self.stack.push(Frame::Async);
        visit::visit_expr_async(self, a);
        self.stack.pop();
    }

    fn visit_expr_call(&mut self, c: &'ast ExprCall) {
        if let Expr::Path(p) = &*c.func
            && let Some(seg) = p.path.segments.last()
        {
            let name = seg.ident.to_string();
            let func = self.lines.range(p.span());
            self.mark_token_closures(func.clone(), &c.args);
            if self.found.is_none() && self.hit(&func) {
                let segs = &p.path.segments;
                let path_form = match (segs.len().checked_sub(2).map(|i| &segs[i]), c.args.first())
                {
                    (Some(owner), Some(first)) => Some((
                        owner.ident.to_string(),
                        self.lines.range(first.span()).end,
                        matches!(first, Expr::Path(f) if f.path.is_ident("self")),
                    )),
                    _ => None,
                };
                self.found = Some(Found {
                    call: Call {
                        name,
                        name_range: self.lines.range(seg.ident.span()),
                        open: self.lines.range(c.paren_token.span.open()).end,
                        has_args: !c.args.is_empty(),
                        start: self.lines.range(c.span()).start,
                        end: self.lines.range(c.span()).end,
                        path_form,
                        method_call: false,
                        qualifier: segs.len().checked_sub(2).map(|i| segs[i].ident.to_string()),
                    },
                    frames: self.stack.clone(),
                    cfg_test: self.tests > 0,
                });
            }
        }
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast ExprMethodCall) {
        let name = m.method.to_string();
        let name_range = self.lines.range(m.method.span());
        self.mark_token_closures(name_range.clone(), &m.args);
        if self.found.is_none() && self.hit(&name_range) {
            self.found = Some(Found {
                call: Call {
                    name,
                    name_range,
                    open: self.lines.range(m.paren_token.span.open()).end,
                    has_args: !m.args.is_empty(),
                    start: self.lines.range(m.span()).start,
                    end: self.lines.range(m.span()).end,
                    path_form: None,
                    method_call: true,
                    qualifier: None,
                },
                frames: self.stack.clone(),
                cfg_test: self.tests > 0,
            });
        }
        visit::visit_expr_method_call(self, m);
    }
}

fn locate(
    file: &syn::File,
    lines: &Lines<'_>,
    at: Range<usize>,
    token_callees: Vec<usize>,
) -> Option<Found> {
    let mut l = Locator {
        lines,
        at,
        token_callees,
        stack: Vec::new(),
        traits: Vec::new(),
        token_closures: Vec::new(),
        tests: 0,
        found: None,
    };
    l.visit_file(file);
    l.found
}

fn edit(d: &Diag, range: Range<usize>, text: impl Into<String>) -> Edit {
    Edit {
        file: d.file.clone(),
        range,
        text: text.into(),
    }
}

/// E0061 at a call of a helper.
fn call_site(
    d: &Diag,
    all: &[Diag],
    file: &syn::File,
    lines: &Lines<'_>,
    tree: &Tree<'_>,
) -> Outcome {
    match arities(&d.message) {
        Some((takes, given)) if takes == given + 1 => {}
        // one argument too many is the `unblock` rule's
        Some((takes, given)) if given == takes + 1 => return Outcome::Skip,
        _ => {
            return Outcome::Report(
                "the call lacks more than the blocking token: fix it by hand".into(),
            );
        }
    }
    let token_callees = all
        .iter()
        .filter(|o| o.code == "E0593" && o.file == d.file)
        .map(|o| o.byte_start)
        .collect();
    let Some(Found {
        call,
        frames,
        cfg_test,
    }) = locate(file, lines, d.byte_start..d.byte_end, token_callees)
    else {
        return Outcome::Report("the call is not in the file's syntax".into());
    };
    let Some(inner) = frames.last() else {
        return Outcome::Report("the call is outside a function".into());
    };
    let is_async = match inner {
        Frame::Fn(f) => f.is_async,
        Frame::Closure(c) => c.is_async,
        Frame::Async => true,
    };
    // where the token goes: first, or after the receiver of a path-form method call. The compiler's note says what the
    // callee is (`method defined here`, `associated function defined here`): a name alone can be another type's
    let after_first = match &call.path_form {
        Some((owner, first_end, is_self)) => {
            let receiver = match d.defined.as_deref() {
                Some(kind) => kind == "method",
                None => *is_self || receiver_method(tree, owner, &call.name),
            };
            receiver.then_some(*first_end)
        }
        None => None,
    };
    let insert = |name: &str| -> (usize, String) {
        match after_first {
            Some(at) => (at, format!(", {name}")),
            None if call.has_args => (
                call.open,
                format!("{name}{}", list_sep(lines.text(), call.open)),
            ),
            None => (call.open, name.to_string()),
        }
    };
    // test code takes the token into its async blocks and helpers (the test's `saman::entry(|b| …)` closure gives it);
    // production code never does: its async code takes an async form or a blocking class
    let in_tests = cfg_test
        || is_test_file(&d.file)
        || frames
            .iter()
            .any(|f| matches!(f, Frame::Fn(i) if i.is_test));
    if is_async {
        let out = async_call(d, &call, &frames, lines, tree, &insert);
        if !(in_tests && matches!(out, Outcome::Report(_))) {
            return out;
        }
    }
    // the token in scope: a closure's or a function's parameter, outward until the function that holds the code
    let mut token: Option<String> = None;
    let mut renames: Vec<Edit> = Vec::new();
    let mut root: Option<&FnInfo> = None;
    for frame in frames.iter().rev() {
        match frame {
            Frame::Closure(c) => {
                if let Some((name, at)) = &c.token {
                    if let Some(real) = name.strip_prefix('_') {
                        renames.push(edit(d, at.clone(), real));
                        token = Some(real.to_string());
                    } else {
                        token = Some(name.clone());
                    }
                    break;
                }
                if c.params == 0 && c.token_api {
                    // the compiler's E0593 for this closure gives it its parameter first
                    return Outcome::Skip;
                }
                if c.is_async {
                    break;
                }
            }
            Frame::Async if in_tests => {}
            Frame::Async => {
                return Outcome::Report(
                    "a sync closure in async code: use a blocking class".into(),
                );
            }
            Frame::Fn(f) => {
                if f.is_async && !in_tests {
                    return Outcome::Report(
                        "a sync closure in async code: use a blocking class".into(),
                    );
                }
                if let Some((name, at)) = &f.token {
                    // a token the function had no use for yet (`_b`, from a trait unit) is named for its use
                    if let Some(real) = name.strip_prefix('_') {
                        renames.push(edit(d, at.clone(), real));
                        token = Some(real.to_string());
                    } else {
                        token = Some(name.clone());
                    }
                }
                root = Some(f);
                break;
            }
        }
    }
    let arg = |name: &str| {
        let (at, text) = insert(name);
        edit(d, at..at, text)
    };
    if let Some(name) = token {
        let mut edits = renames;
        edits.push(arg(&name));
        return Outcome::Edit(edits);
    }
    let Some(f) = root else {
        return Outcome::Report("no function holds the call".into());
    };
    let Some((body_open, body_close)) = f.body else {
        return Outcome::Report("the function has no body".into());
    };
    if f.is_main || f.is_test {
        if !f.returns_unit {
            return Outcome::Report(
                "a thread root that returns a value: wrap its body in `saman::entry` by hand"
                    .into(),
            );
        }
        let unwrap = if f.is_test {
            ".unwrap()"
        } else {
            ".unwrap_or_else(|e| panic!(\"{e}\"))"
        };
        let name = free_name(&f.taken);
        return Outcome::Edit(vec![
            edit(d, body_open..body_open, format!("saman::entry(|{name}| {{")),
            edit(d, body_close..body_close, format!("}}){unwrap};")),
            arg(&name),
        ]);
    }
    // a function that has no token takes one: its callers report it in the next round
    let name = free_name(&f.taken);
    let add = param_edit(
        &d.file,
        lines.text(),
        (f.open, f.receiver_end, f.has_inputs),
        &name,
    );
    let Some((trait_name, method)) = &f.owner else {
        return Outcome::Edit(vec![add, arg(&name)]);
    };
    // a trait method is one unit: its declaration and every impl take the token in this group, or none does
    match trait_unit(tree, trait_name, method, &d.file, f.open) {
        Ok(mut others) => {
            others.push(add);
            others.push(arg(&name));
            Outcome::Edit(others)
        }
        Err(why) => Outcome::Report(why),
    }
}

/// E0061 in async code: the callee's async form, awaited; else a call of our own on the blocking class of the
/// helpers it reaches, its result passed on with `?`; else a report ([`class::choose`]). INSERT places the token in
/// the call.
fn async_call(
    d: &Diag,
    call: &Call,
    frames: &[Frame],
    lines: &Lines<'_>,
    tree: &Tree<'_>,
    insert: &dyn Fn(&str) -> (usize, String),
) -> Outcome {
    let site = form::Site {
        caller: &d.file,
        at: call.start,
        name: &call.name,
        form: async_name(&call.name),
        method_call: call.method_call,
        qualifier: call.qualifier.as_deref(),
        defined_at: d.defined_at.as_ref().map(|(f, at)| (f.as_path(), *at)),
    };
    let proven = form::proven(tree, &site);
    let class = match class::choose(tree, &d.file, &call.name, proven) {
        class::Choice::AsyncForm(name) => {
            return Outcome::Edit(vec![
                edit(d, call.name_range.clone(), name),
                edit(d, call.end..call.end, ".await"),
            ]);
        }
        class::Choice::Report(why) => return Outcome::Report(why),
        class::Choice::Class(class) => class,
    };
    let text = lines.text();
    if !text
        .get(call.end..)
        .is_some_and(|rest| rest.trim_start().starts_with('?'))
    {
        return Outcome::Report(format!(
            "an async caller of `{}` that does not pass its result on with `?`: run it on the `{class}` class by hand",
            call.name
        ));
    }
    // the `?` after the class call passes a `villa::Error` on: only an async function's return type says where to
    let f = match frames.last() {
        Some(Frame::Fn(f)) => f,
        Some(Frame::Async) => {
            return Outcome::Report(format!(
                "an async block calls `{}`: the error type of its `?` is not known: run it on the `{class}` class by \
                 hand",
                call.name
            ));
        }
        _ => {
            return Outcome::Report(format!(
                "an async closure calls `{}`: the error type of its `?` is not known: run it on the `{class}` class \
                 by hand",
                call.name
            ));
        }
    };
    let Some(call_text) = text.get(call.start..call.end) else {
        return Outcome::Report("the call is not in the file's text".into());
    };
    if let Some(why) = class::wrap_refusal(tree, text, f, call_text) {
        return Outcome::Report(format!("{why}: run it on the `{class}` class by hand"));
    }
    let token = free_name(&f.taken);
    let (at, put) = insert(&token);
    let (Some(head), Some(tail)) = (text.get(call.start..at), text.get(at..call.end)) else {
        return Outcome::Report("the call is not in the file's text".into());
    };
    Outcome::Edit(vec![edit(
        d,
        call.start..call.end,
        format!(
            "saman::blocking::{class}.run(\"{}\", move |{token}| {head}{put}{tail}).await?",
            call.name
        ),
    )])
}

/// Whether TREE has a method NAME with a receiver in `trait OWNER`, `impl OWNER` or `impl OWNER for …`/`impl … for
/// OWNER`: a path-form call of it (`OWNER::NAME(x, …)`) takes the token after its first argument.
fn receiver_method(tree: &Tree<'_>, owner: &str, name: &str) -> bool {
    struct Methods<'a> {
        owner: &'a str,
        name: &'a str,
        found: bool,
    }
    fn has_receiver(sig: &Signature) -> bool {
        matches!(sig.inputs.first(), Some(FnArg::Receiver(_)))
    }
    fn last_ident(t: &Type) -> Option<String> {
        match t {
            Type::Path(p) => p.path.segments.last().map(|s| s.ident.to_string()),
            _ => None,
        }
    }
    impl<'ast> Visit<'ast> for Methods<'_> {
        fn visit_item_trait(&mut self, i: &'ast syn::ItemTrait) {
            if i.ident == self.owner {
                self.found |= i.items.iter().any(|it| {
                    matches!(it, syn::TraitItem::Fn(f) if f.sig.ident == self.name && has_receiver(&f.sig))
                });
            }
            visit::visit_item_trait(self, i);
        }

        fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
            let of_trait = i
                .trait_
                .as_ref()
                .and_then(|(_, p, _)| p.segments.last())
                .is_some_and(|s| s.ident == self.owner);
            if of_trait || last_ident(&i.self_ty).as_deref() == Some(self.owner) {
                self.found |= i.items.iter().any(|it| {
                    matches!(it, syn::ImplItem::Fn(f) if f.sig.ident == self.name && has_receiver(&f.sig))
                });
            }
            visit::visit_item_impl(self, i);
        }
    }
    let (def, generic) = (format!("fn {name}("), format!("fn {name}<"));
    tree.files().iter().any(|f| {
        let Ok(src) = tree.source(f) else {
            return false;
        };
        if !((src.text.contains(&def) || src.text.contains(&generic)) && src.text.contains(owner)) {
            return false;
        }
        let Some(parsed) = &src.parsed else {
            return false;
        };
        let mut v = Methods {
            owner,
            name,
            found: false,
        };
        v.visit_file(parsed);
        v.found
    })
}

/// The edits that give the token to every other signature of METHOD of the trait TRAIT_NAME in TREE: its declaration
/// and each impl, all but the one in FILE whose parameters open at OPEN (the caller's own edit). A signature that does
/// not use it yet takes `_b`; a declaration without a body takes `b`. An error when the workspace has no single
/// declaration of the method (the trait is not ours, or two traits share the name): the unit cannot be made whole.
fn trait_unit(
    tree: &Tree<'_>,
    trait_name: &str,
    method: &str,
    file: &Path,
    open: usize,
) -> Result<Vec<Edit>, String> {
    struct Sigs<'a> {
        trait_name: &'a str,
        method: &'a str,
        lines: &'a Lines<'a>,
        /// Each signature found: whether it is the declaration, its place, whether it has a token, the token's name.
        found: Vec<(bool, Place, bool, String)>,
    }
    impl<'ast> Visit<'ast> for Sigs<'_> {
        fn visit_item_trait(&mut self, i: &'ast syn::ItemTrait) {
            if i.ident == self.trait_name {
                for item in &i.items {
                    if let syn::TraitItem::Fn(f) = item
                        && f.sig.ident == self.method
                    {
                        self.found.push((
                            true,
                            sig_place(&f.sig, self.lines),
                            sig_token(&f.sig, self.lines).is_some(),
                            token_param_name(&f.sig, f.default.as_ref()),
                        ));
                    }
                }
            }
            visit::visit_item_trait(self, i);
        }

        fn visit_item_impl(&mut self, i: &'ast syn::ItemImpl) {
            let ours = i
                .trait_
                .as_ref()
                .and_then(|(_, p, _)| p.segments.last())
                .is_some_and(|s| s.ident == self.trait_name);
            if ours {
                for item in &i.items {
                    if let syn::ImplItem::Fn(f) = item
                        && f.sig.ident == self.method
                    {
                        self.found.push((
                            false,
                            sig_place(&f.sig, self.lines),
                            sig_token(&f.sig, self.lines).is_some(),
                            token_param_name(&f.sig, Some(&f.block)),
                        ));
                    }
                }
            }
            visit::visit_item_impl(self, i);
        }
    }
    let mut edits = Vec::new();
    let mut declarations = 0;
    for path in tree.files() {
        let src = tree
            .source(path)
            .map_err(|e| format!("the trait `{trait_name}`: {path:?} cannot be read: {e}"))?;
        // a cheap test first: most files never name the trait
        if !src.text.contains(trait_name) {
            continue;
        }
        let Some(parsed) = &src.parsed else {
            continue;
        };
        let lines = Lines::new(&src.text);
        let mut v = Sigs {
            trait_name,
            method,
            lines: &lines,
            found: Vec::new(),
        };
        v.visit_file(parsed);
        let here = same_file(path, file);
        for (is_decl, place, has_token, name) in v.found {
            declarations += usize::from(is_decl);
            if has_token || (here && place.0 == open) {
                continue;
            }
            edits.push(param_edit(path, &src.text, place, &name));
        }
    }
    if declarations != 1 {
        return Err(format!(
            "the trait method `{trait_name}::{method}` has {declarations} declarations in the workspace, not one: \
             give its declaration and every impl the token by hand"
        ));
    }
    Ok(edits)
}

/// The token's name for a signature of a trait unit: a free name ([`free_name`]); `_` and that name where a BODY does
/// not use it yet (a declaration without a body has no unused binding).
fn token_param_name(sig: &Signature, body: Option<&syn::Block>) -> String {
    let name = free_name(&bound_names(sig, body));
    if body.is_some() {
        format!("_{name}")
    } else {
        name
    }
}

/// Whether FILE is a test file: under a `tests` folder, or named `tests.rs` or `tests_*.rs`.
fn is_test_file(file: &Path) -> bool {
    file.components().any(|c| c.as_os_str() == "tests")
        || file
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n == "tests.rs" || n.starts_with("tests_"))
}

/// Whether A and B name the same file (the compiler's path and the package walk's may differ by a link).
fn same_file(a: &Path, b: &Path) -> bool {
    a == b
        || matches!(
            (std::fs::canonicalize(a), std::fs::canonicalize(b)),
            (Ok(x), Ok(y)) if x == y
        )
}

/// E0593 at a closure that must take the token. rustc puts the primary span on the callee (`spawn_thread` in
/// `saman::spawn_thread(|| 1)`, the method's name in `x.run(|| 1)`) and only labels the closure, so the closure is the
/// callee's argument with no parameters; a span at the closure's own `|` is taken too.
fn closure_arity(d: &Diag, file: &syn::File, lines: &Lines<'_>) -> Outcome {
    if !(d.message.contains("expected to take 1 argument")
        && d.message.contains("but it takes 0 arguments"))
    {
        return Outcome::Report("a closure of the wrong arity: fix it by hand".into());
    }
    struct Closures<'a> {
        lines: &'a Lines<'a>,
        at: Range<usize>,
        header: Option<Range<usize>>,
    }
    impl Closures<'_> {
        fn header_of(&self, c: &ExprClosure) -> Range<usize> {
            self.lines.range(c.or1_token.spans[0]).start..self.lines.range(c.or2_token.spans[0]).end
        }

        /// The first closure with no parameters among the arguments of a callee where the span starts.
        fn closure_arg<'e>(&mut self, callee: Range<usize>, args: impl Iterator<Item = &'e Expr>) {
            if self.header.is_some() || !callee.contains(&self.at.start) {
                return;
            }
            let found = args
                .filter_map(|a| match a {
                    Expr::Closure(c) if c.inputs.is_empty() => Some(self.header_of(c)),
                    _ => None,
                })
                .next();
            self.header = found;
        }
    }
    impl<'ast> Visit<'ast> for Closures<'_> {
        fn visit_expr_call(&mut self, c: &'ast ExprCall) {
            let callee = self.lines.range(c.func.span());
            self.closure_arg(callee, c.args.iter());
            visit::visit_expr_call(self, c);
        }

        fn visit_expr_method_call(&mut self, m: &'ast ExprMethodCall) {
            let callee = self.lines.range(m.method.span());
            self.closure_arg(callee, m.args.iter());
            visit::visit_expr_method_call(self, m);
        }

        fn visit_expr_closure(&mut self, c: &'ast ExprClosure) {
            let header = self.header_of(c);
            if self.header.is_none() && header.start == self.at.start && c.inputs.is_empty() {
                self.header = Some(header);
            }
            visit::visit_expr_closure(self, c);
        }
    }
    let mut v = Closures {
        lines,
        at: d.byte_start..d.byte_end,
        header: None,
    };
    v.visit_file(file);
    match v.header {
        Some(h) => Outcome::Edit(vec![edit(d, h, "|_b|")]),
        None => Outcome::Report("the closure is not in the file's syntax".into()),
    }
}
