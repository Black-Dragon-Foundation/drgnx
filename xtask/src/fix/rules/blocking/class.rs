//! What an async caller does with a sync call that lacks the token (docs/develop/standards/README.md, "The fixer"):
//! the callee's async form when the workspace defines one, else the blocking class of the helpers the callee reaches,
//! else a report. The fixer never writes a name that does not exist.

use std::collections::BTreeSet;
use std::path::Path;

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, GenericArgument, ImplItemFn, ItemFn, PathArguments, Signature, TraitItemFn, Type};

use super::super::super::Tree;
use super::super::super::span::Lines;
use super::{FnInfo, sig_token};

/// What an async caller does with the call.
pub(super) enum Choice {
    /// The callee's async form, by name, awaited.
    AsyncForm(String),
    /// The blocking class (a static of `saman::blocking`) to run the call on.
    Class(&'static str),
    /// Neither can be chosen: why.
    Report(String),
}

/// The helpers by what they wait for: a body that holds one of the texts waits on the class.
const CLASSES: [(&str, &[&str]); 3] = [
    ("FS", &["eitri::"]),
    (
        "GIT",
        &["draugr::git", "git_program", "gix::", "git(", "git_at("],
    ),
    (
        "SQLITE",
        &["urdr::open_store", "Store::spawn", "rusqlite::"],
    ),
];

/// How many calls deep the search follows the token from the callee.
const DEPTH: usize = 3;

/// The choice for a call of NAME in CALLER (a file), whose async form would be ASYNC_FORM.
pub(super) fn choose(tree: &Tree<'_>, caller: &Path, name: &str, async_form: &str) -> Choice {
    if defined(tree, async_form) {
        return Choice::AsyncForm(async_form.to_string());
    }
    let mut classes: BTreeSet<&'static str> = BTreeSet::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut names = vec![name.to_string()];
    for _ in 0..=DEPTH {
        let mut next = Vec::new();
        for n in names {
            if !seen.insert(n.clone()) {
                continue;
            }
            for body in bodies(tree, caller, &n) {
                let found: Vec<&'static str> = CLASSES
                    .iter()
                    .filter(|(_, texts)| texts.iter().any(|t| body.text.contains(t)))
                    .map(|(class, _)| *class)
                    .collect();
                if found.is_empty() {
                    next.extend(body.given);
                } else {
                    classes.extend(found);
                }
            }
        }
        names = next;
    }
    let mut it = classes.iter();
    match (it.next(), it.next()) {
        (Some(class), None) => Choice::Class(class),
        (None, _) => Choice::Report(format!(
            "an async caller of `{name}`, which has no async form and reaches no helper of a blocking class: run it \
             on a class by hand"
        )),
        (Some(_), Some(_)) => Choice::Report(format!(
            "an async caller of `{name}`, which reaches helpers of several blocking classes ({}): run it on a class \
             by hand",
            classes.iter().copied().collect::<Vec<_>>().join(", ")
        )),
    }
}

/// Why the class call cannot be written for CALL (its text) in the async function F of a file whose text is TEXT, or
/// None when it can. The call becomes `CLASS.run("NAME", move |b| CALL).await??`: the first `?` passes a
/// `villa::Error` on, so F's error must convert from it; the closure is `move` and `'static`, so it must capture no
/// borrow.
pub(super) fn wrap_refusal(tree: &Tree<'_>, text: &str, f: &FnInfo, call: &str) -> Option<String> {
    if let Err(why) = error_converts(tree, text, f.ret.as_deref()) {
        return Some(why);
    }
    let Ok(expr) = syn::parse_str::<Expr>(call) else {
        return Some("the call does not parse alone".into());
    };
    let mut used = Used(Vec::new());
    used.visit_expr(&expr);
    f.borrowed.iter().find(|n| used.0.contains(n)).map(|n| {
        format!("the class call would capture `{n}`, a borrow, in a closure that must be `'static`")
    })
}

/// The plain names (`x`, `self`) an expression uses.
struct Used(Vec<String>);

impl<'ast> Visit<'ast> for Used {
    fn visit_expr_path(&mut self, p: &'ast syn::ExprPath) {
        if p.qself.is_none()
            && let Some(i) = p.path.get_ident()
        {
            self.0.push(i.to_string());
        }
        visit::visit_expr_path(self, p);
    }
}

/// Whether the error of RET (a return type's text, in a file whose text is TEXT) converts from `villa::Error`:
/// `villa::Result<T>`, `Result<T>` with `use villa::Result`, `Result<T, villa::Error>`, or `Result<T, E>` where TREE
/// holds `impl From<villa::Error> for E`. Else why not.
fn error_converts(tree: &Tree<'_>, text: &str, ret: Option<&str>) -> Result<(), String> {
    let Some(ret) = ret else {
        return Err(
            "the caller returns `()`, so `?` cannot pass the class call's `villa::Error` on".into(),
        );
    };
    let not_result = || {
        format!(
            "the caller returns `{ret}`, not a `Result` whose error converts from `villa::Error`"
        )
    };
    let Ok(Type::Path(p)) = syn::parse_str::<Type>(ret) else {
        return Err(not_result());
    };
    let names = |path: &syn::Path| -> Vec<String> {
        path.segments.iter().map(|s| s.ident.to_string()).collect()
    };
    let path = names(&p.path);
    let Some(last) = p.path.segments.last().filter(|s| s.ident == "Result") else {
        return Err(not_result());
    };
    let args: Vec<&Type> = match &last.arguments {
        PathArguments::AngleBracketed(a) => a
            .args
            .iter()
            .filter_map(|g| match g {
                GenericArgument::Type(t) => Some(t),
                _ => None,
            })
            .collect(),
        _ => Vec::new(),
    };
    match args.as_slice() {
        [_] if path == ["villa", "Result"] => Ok(()),
        [_] if path == ["Result"] && imports_villa_result(text) => Ok(()),
        [_] => Err(format!(
            "the caller returns `{ret}`, whose error is not known to convert from `villa::Error`"
        )),
        [_, Type::Path(e)] => {
            let err = names(&e.path);
            if err == ["villa", "Error"] {
                return Ok(());
            }
            let name = err.last().cloned().unwrap_or_default();
            let from = format!("From<villa::Error> for {name}");
            if tree
                .files()
                .iter()
                .any(|f| tree.source(f).is_ok_and(|s| s.text.contains(&from)))
            {
                Ok(())
            } else {
                Err(format!(
                    "the caller's error `{name}` does not convert from `villa::Error`"
                ))
            }
        }
        _ => Err(not_result()),
    }
}

/// Whether TEXT imports `villa::Result` (`use villa::Result;` or `use villa::{…, Result, …};`).
fn imports_villa_result(text: &str) -> bool {
    text.contains("use villa::Result;")
        || text.match_indices("use villa::{").any(|(at, _)| {
            text[at..]
                .split_once('}')
                .is_some_and(|(list, _)| list.split([',', '{', ' ', '\n']).any(|w| w == "Result"))
        })
}

/// Whether the workspace defines a function NAME.
fn defined(tree: &Tree<'_>, name: &str) -> bool {
    let (call, generic) = (format!("fn {name}("), format!("fn {name}<"));
    tree.files().iter().any(|f| {
        tree.source(f)
            .is_ok_and(|s| s.text.contains(&call) || s.text.contains(&generic))
    })
}

/// A function's body as the search reads it.
struct Body {
    text: String,
    /// The functions it gives its token to.
    given: Vec<String>,
}

/// The bodies of the functions named NAME: those of CALLER's package when it has any, else every one.
fn bodies(tree: &Tree<'_>, caller: &Path, name: &str) -> Vec<Body> {
    let (call, generic) = (format!("fn {name}("), format!("fn {name}<"));
    let home = tree.package_dir(caller);
    let mut own = Vec::new();
    let mut other = Vec::new();
    for f in tree.files() {
        let Ok(src) = tree.source(f) else {
            continue;
        };
        if !(src.text.contains(&call) || src.text.contains(&generic)) {
            continue;
        }
        let Some(parsed) = &src.parsed else {
            continue;
        };
        let lines = Lines::new(&src.text);
        let mut v = Defs {
            name,
            lines: &lines,
            found: Vec::new(),
        };
        v.visit_file(parsed);
        if home.is_some() && tree.package_dir(f) == home {
            own.extend(v.found);
        } else {
            other.extend(v.found);
        }
    }
    if own.is_empty() { other } else { own }
}

/// The definitions of one name in a file.
struct Defs<'a> {
    name: &'a str,
    lines: &'a Lines<'a>,
    found: Vec<Body>,
}

impl Defs<'_> {
    fn add(&mut self, sig: &Signature, block: &syn::Block) {
        if sig.ident != self.name {
            return;
        }
        let range = self.lines.range(block.span());
        let text = self.lines.text().get(range).unwrap_or_default().to_string();
        let given = match sig_token(sig, self.lines) {
            Some((token, _)) => {
                let mut g = Given {
                    token: &token,
                    names: Vec::new(),
                };
                g.visit_block(block);
                g.names
            }
            None => Vec::new(),
        };
        self.found.push(Body { text, given });
    }
}

impl<'ast> Visit<'ast> for Defs<'_> {
    fn visit_item_fn(&mut self, i: &'ast ItemFn) {
        self.add(&i.sig, &i.block);
        visit::visit_item_fn(self, i);
    }

    fn visit_impl_item_fn(&mut self, i: &'ast ImplItemFn) {
        self.add(&i.sig, &i.block);
        visit::visit_impl_item_fn(self, i);
    }

    fn visit_trait_item_fn(&mut self, i: &'ast TraitItemFn) {
        if let Some(block) = &i.default {
            self.add(&i.sig, block);
        }
        visit::visit_trait_item_fn(self, i);
    }
}

/// The calls in a body that pass TOKEN: as the first argument, or the second (a path-form method call).
struct Given<'a> {
    token: &'a str,
    names: Vec<String>,
}

fn is_token(e: &Expr, token: &str) -> bool {
    match e {
        Expr::Path(p) => p.path.is_ident(token),
        Expr::Reference(r) => is_token(&r.expr, token),
        _ => false,
    }
}

impl<'ast> Visit<'ast> for Given<'_> {
    fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
        if c.args.iter().take(2).any(|a| is_token(a, self.token))
            && let Expr::Path(p) = &*c.func
            && let Some(seg) = p.path.segments.last()
        {
            self.names.push(seg.ident.to_string());
        }
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast syn::ExprMethodCall) {
        if m.args.first().is_some_and(|a| is_token(a, self.token)) {
            self.names.push(m.method.to_string());
        }
        visit::visit_expr_method_call(self, m);
    }
}
