//! Rule `blocking`: the callers of the blocking helpers take the `&saman::Blocking` token (docs/develop/standards/
//! concurrency.md, "The `&Blocking` token"). The compiler drives it, after a helper's signature gained the token:
//! - E0061 ("this function takes N arguments but N-1 were supplied") at a call of a helper:
//!   - in `async` code the call becomes the helper's async form and is awaited (`write(p, t)` becomes
//!     `write_async(p, t).await`);
//!   - in sync code with a token in scope (a parameter or a closure's parameter) the token is passed: `write(b, p, t)`;
//!   - in a sync function with no token the function gets the parameter `b: &saman::Blocking` and passes it; its own
//!     callers then report E0061 in the next round, so the token goes up the call graph to a root;
//!   - a root (a `main` that returns nothing, a `#[test]` that returns nothing) has its body wrapped in `saman::entry`;
//! - E0593 ("closure is expected to take 1 argument, but it takes 0"), at a closure given to `saman::spawn_thread`,
//!   `spawn_blocking`, `block_in_place` or `Class::run`: the closure takes `_b`. A call inside it that needs the token
//!   then names it `b`.
//!
//! What it cannot decide it reports: a root that returns a value, a sync closure in async code, a call with more than
//! the token missing.

use std::ops::Range;

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{
    Attribute, Expr, ExprCall, ExprClosure, ExprMethodCall, FnArg, Pat, ReturnType, Signature, Type,
};

use super::super::span::Lines;
use super::super::{Diag, Edit, Outcome, Rule};

/// Where the token type lives for the code that the rule writes.
const TOKEN_TYPE: &str = "saman::Blocking";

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

    fn edits(&self, d: &Diag, all: &[Diag], file: &syn::File, text: &str) -> Outcome {
        let lines = Lines::new(text);
        match d.code.as_str() {
            "E0061" => call_site(d, all, file, &lines),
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
        .collect()
    }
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
    /// The name of a `&Blocking` parameter.
    token: Option<String>,
    /// Where `(` of the parameters ends, and where the receiver ends, if it has one.
    open: usize,
    receiver_end: Option<usize>,
    has_inputs: bool,
    /// Where the body's `{` ends and its `}` starts.
    body: Option<(usize, usize)>,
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
    /// Where `(` ends, whether arguments follow, and where the whole call ends.
    open: usize,
    has_args: bool,
    end: usize,
}

struct Found {
    call: Call,
    frames: Vec<Frame>,
}

struct Locator<'a> {
    lines: &'a Lines<'a>,
    at: Range<usize>,
    /// Where the check's E0593 diagnostics of this file start: each is at a callee that gives its closure the token.
    token_callees: Vec<usize>,
    stack: Vec<Frame>,
    /// Closures that are arguments of a token API, by where their header starts.
    token_closures: Vec<usize>,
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

impl Locator<'_> {
    fn fn_info(&self, sig: &Signature, attrs: &[Attribute], body: Option<&syn::Block>) -> FnInfo {
        let token = sig.inputs.iter().find_map(|a| match a {
            FnArg::Typed(t) if is_token_type(&t.ty) => match &*t.pat {
                Pat::Ident(i) => Some(i.ident.to_string()),
                _ => None,
            },
            _ => None,
        });
        let receiver_end = match sig.inputs.first() {
            Some(FnArg::Receiver(r)) => Some(self.lines.range(r.span()).end),
            _ => None,
        };
        FnInfo {
            is_async: sig.asyncness.is_some(),
            is_test: is_test(attrs),
            is_main: sig.ident == "main" && self.stack.is_empty(),
            returns_unit: matches!(sig.output, ReturnType::Default),
            token,
            open: self.lines.range(sig.paren_token.span.open()).end,
            receiver_end,
            has_inputs: !sig.inputs.is_empty(),
            body: body.map(|b| {
                (
                    self.lines.range(b.brace_token.span.open()).end,
                    self.lines.range(b.brace_token.span.close()).start,
                )
            }),
        }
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

    fn visit_impl_item_fn(&mut self, i: &'ast syn::ImplItemFn) {
        let info = self.fn_info(&i.sig, &i.attrs, Some(&i.block));
        self.in_fn(info, |s| visit::visit_impl_item_fn(s, i));
    }

    fn visit_trait_item_fn(&mut self, i: &'ast syn::TraitItemFn) {
        let info = self.fn_info(&i.sig, &i.attrs, i.default.as_ref());
        self.in_fn(info, |s| visit::visit_trait_item_fn(s, i));
    }

    fn visit_expr_closure(&mut self, c: &'ast ExprClosure) {
        let token = c.inputs.first().and_then(|p| {
            let mut p = p;
            if let Pat::Type(t) = p {
                p = &t.pat;
            }
            match p {
                Pat::Ident(i) => Some((i.ident.to_string(), self.lines.range(i.ident.span()))),
                _ => None,
            }
        });
        let header_start = self.lines.range(c.or1_token.spans[0]).start;
        self.stack.push(Frame::Closure(ClosureInfo {
            is_async: c.asyncness.is_some(),
            token,
            params: c.inputs.len(),
            token_api: self.token_closures.contains(&header_start),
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
                self.found = Some(Found {
                    call: Call {
                        name,
                        name_range: self.lines.range(seg.ident.span()),
                        open: self.lines.range(c.paren_token.span.open()).end,
                        has_args: !c.args.is_empty(),
                        end: self.lines.range(c.span()).end,
                    },
                    frames: self.stack.clone(),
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
                    end: self.lines.range(m.span()).end,
                },
                frames: self.stack.clone(),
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
        token_closures: Vec::new(),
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
fn call_site(d: &Diag, all: &[Diag], file: &syn::File, lines: &Lines<'_>) -> Outcome {
    match arities(&d.message) {
        Some((takes, given)) if takes == given + 1 => {}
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
    let Some(Found { call, frames }) = locate(file, lines, d.byte_start..d.byte_end, token_callees)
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
    if is_async {
        let async_form = async_name(&call.name);
        return Outcome::Edit(vec![
            edit(d, call.name_range.clone(), async_form),
            edit(d, call.end..call.end, ".await"),
        ]);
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
            Frame::Async => {
                return Outcome::Report(
                    "a sync closure in async code: use a blocking class".into(),
                );
            }
            Frame::Fn(f) => {
                if f.is_async {
                    return Outcome::Report(
                        "a sync closure in async code: use a blocking class".into(),
                    );
                }
                token.clone_from(&f.token);
                root = Some(f);
                break;
            }
        }
    }
    let arg = |name: &str| {
        let text = if call.has_args {
            format!("{name}, ")
        } else {
            name.to_string()
        };
        edit(d, call.open..call.open, text)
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
        return Outcome::Edit(vec![
            edit(d, body_open..body_open, "saman::entry(|b| {"),
            edit(d, body_close..body_close, format!("}}){unwrap};")),
            arg("b"),
        ]);
    }
    // a function that has no token takes one: its callers report it in the next round
    let param = format!("b: &{TOKEN_TYPE}");
    let add = match (f.receiver_end, f.has_inputs) {
        (Some(at), _) => edit(d, at..at, format!(", {param}")),
        (None, true) => edit(d, f.open..f.open, format!("{param}, ")),
        (None, false) => edit(d, f.open..f.open, param),
    };
    Outcome::Edit(vec![add, arg("b")])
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
