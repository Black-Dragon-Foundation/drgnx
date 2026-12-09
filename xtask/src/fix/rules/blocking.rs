//! Rule `blocking`: the callers of the blocking helpers take the `&saman::Blocking` token (docs/develop/standards/
//! concurrency.md, "The `&Blocking` token"). The compiler drives it, after a helper's signature gained the token:
//! - E0061 ("this function takes N arguments but N-1 were supplied") at a call of a helper:
//!   - in `async` code the call becomes the helper's async form and is awaited (`write(p, t)` becomes
//!     `write_async(p, t).await`);
//!   - in sync code with a token in scope (a parameter or a closure's parameter) the token is passed: `write(b, p, t)`;
//!   - in a sync function with no token the function gets the parameter `b: &saman::Blocking` and passes it; its own
//!     callers then report E0061 in the next round, so the token goes up the call graph to a root;
//!   - a method of a trait (in `impl Trait for T`, or a trait's default body) is one unit: the trait's declaration and
//!     every impl of the method in the run's packages take the parameter in the same group (`_b` where it is not used
//!     yet, `b` in a declaration without a body), so the group applies whole or is reverted whole; never an impl alone.
//!     No single declaration in the workspace (a foreign trait, two traits of one name): the site is reported;
//!   - a closure's first parameter is the token only when it has the token's type, the compiler named its callee as
//!     one that gives the token (E0593 in the same check), or it is named `b` or `_b`; any other (`.map(|p| …)`)
//!     is never passed as the token;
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
    /// The trait of the `impl Trait for T` or `trait Trait` the visit is in (none: an inherent impl or none).
    traits: Vec<Option<String>>,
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

/// The edit that gives the function at PLACE (see [`sig_place`]) in FILE the token parameter NAME.
fn param_edit(file: &Path, place: Place, name: &str) -> Edit {
    let param = format!("{name}: &{TOKEN_TYPE}");
    let (at, text) = match place {
        (_, Some(at), _) => (at, format!(", {param}")),
        (open, None, true) => (open, format!("{param}, ")),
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
                Pat::Ident(i) if typed || token_api || i.ident == "b" || i.ident == "_b" => {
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
        traits: Vec::new(),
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
fn call_site(
    d: &Diag,
    all: &[Diag],
    file: &syn::File,
    lines: &Lines<'_>,
    tree: &Tree<'_>,
) -> Outcome {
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
    let add = param_edit(&d.file, (f.open, f.receiver_end, f.has_inputs), "b");
    let Some((trait_name, method)) = &f.owner else {
        return Outcome::Edit(vec![add, arg("b")]);
    };
    // a trait method is one unit: its declaration and every impl take the token in this group, or none does
    match trait_unit(tree, trait_name, method, &d.file, f.open) {
        Ok(mut others) => {
            others.push(add);
            others.push(arg("b"));
            Outcome::Edit(others)
        }
        Err(why) => Outcome::Report(why),
    }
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
        /// Each signature found: whether it is the declaration, whether it has a body, its place, its token.
        found: Vec<(bool, bool, Place, bool)>,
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
                            f.default.is_some(),
                            sig_place(&f.sig, self.lines),
                            sig_token(&f.sig, self.lines).is_some(),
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
                            true,
                            sig_place(&f.sig, self.lines),
                            sig_token(&f.sig, self.lines).is_some(),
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
        for (is_decl, has_body, place, has_token) in v.found {
            declarations += usize::from(is_decl);
            if has_token || (here && place.0 == open) {
                continue;
            }
            let name = if is_decl && !has_body { "b" } else { "_b" };
            edits.push(param_edit(path, place, name));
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
