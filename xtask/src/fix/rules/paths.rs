//! Rule `paths`: a call of a `std` function that blocks its thread becomes the call of the owner's token form
//! (the blocking-IO lint, docs/develop/standards/files.md, sockets.md, concurrency.md). The compiler drives it, with the
//! generated `clippy.toml` of the crate:
//! - `clippy::disallowed_methods` at a call of a banned path ([`FORMS`]): a path call (`std::fs::remove_file(p)`,
//!   `fs::remove_file(p)`, `remove_file(p)`) names the owner's function instead (`eitri::fs::remove_file(p)`); a method
//!   call (`h.join()`, `rx.recv()`, `rx.recv_timeout(d)`) becomes a call of the owner's function with the receiver first
//!   (`saman::join(h)`, `saman::recv(&rx)`). The new call lacks the token: the `blocking` rule gives it in the next round
//!   (run both: `fix=paths,blocking`), and an async caller gets the form's `_async` function there;
//! - `unused_imports` at the import that the rename left unused: the import goes (a leaf of a group, or the whole `use`);
//! - `clippy::needless_borrow` (and `needless_borrows_for_generic_args`) at the `&` of a call written with a borrowed
//!   receiver (`saman::recv(b, &rx)`, `eitri::fs::present(b, &path)`) whose receiver is a reference already: the `&` goes.
//!
//! The path in the call position only: a banned function that is not called (`.map(std::fs::remove_file)`) is reported,
//! for a token form takes one argument more than the function it replaces.

use std::ops::Range;

use syn::spanned::Spanned;
use syn::visit::{self, Visit};
use syn::{Expr, ExprCall, ExprMethodCall, ItemUse, UseTree};

use super::super::span::Lines;
use super::super::{Diag, Edit, Outcome, Rule, Tree};

/// How a banned function is called, and so how its form is written.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Shape {
    /// `path(args)`: only the path changes.
    Path,
    /// `receiver.name(args)` becomes `form(receiver, args)`.
    Method,
    /// `receiver.name(args)` becomes `form(&receiver, args)`: the form borrows what the method borrowed.
    Borrowed,
}

/// The banned paths of the blocking-IO lint (standards.toml) with the owner's function and the call's shape.
const FORMS: &[(&str, &str, Shape)] = &[
    ("std::fs::read", "eitri::fs::read", Shape::Path),
    ("std::fs::read_dir", "eitri::fs::read_dir", Shape::Path),
    ("std::fs::read_link", "eitri::fs::read_link", Shape::Path),
    ("std::fs::metadata", "eitri::fs::metadata", Shape::Path),
    (
        "std::fs::symlink_metadata",
        "eitri::fs::symlink_metadata",
        Shape::Path,
    ),
    ("std::fs::exists", "eitri::fs::exists", Shape::Path),
    (
        "std::fs::canonicalize",
        "eitri::fs::canonicalize",
        Shape::Path,
    ),
    ("std::fs::copy", "eitri::fs::copy", Shape::Path),
    ("std::fs::hard_link", "eitri::fs::hard_link", Shape::Path),
    (
        "std::os::unix::fs::symlink",
        "eitri::fs::symlink",
        Shape::Path,
    ),
    (
        "std::fs::set_permissions",
        "eitri::fs::set_permissions",
        Shape::Path,
    ),
    ("std::fs::create_dir", "eitri::fs::create_dir", Shape::Path),
    (
        "std::fs::create_dir_all",
        "eitri::fs::create_dir_all",
        Shape::Path,
    ),
    (
        "std::fs::remove_file",
        "eitri::fs::remove_file",
        Shape::Path,
    ),
    ("std::fs::remove_dir", "eitri::fs::remove_dir", Shape::Path),
    (
        "std::fs::remove_dir_all",
        "eitri::fs::remove_dir_all",
        Shape::Path,
    ),
    ("std::fs::File::open", "eitri::fs::open", Shape::Path),
    (
        "std::os::unix::net::UnixListener::bind",
        "eitri::socket::listen_unix",
        Shape::Path,
    ),
    (
        "std::os::unix::net::UnixStream::connect",
        "eitri::socket::connect_unix",
        Shape::Path,
    ),
    (
        "std::net::TcpStream::connect",
        "eitri::socket::connect_tcp",
        Shape::Path,
    ),
    (
        "std::net::TcpStream::connect_timeout",
        "eitri::socket::connect_tcp_timeout",
        Shape::Path,
    ),
    // the questions asked of a path: the receiver is borrowed, as the method borrowed it
    (
        "std::path::Path::exists",
        "eitri::fs::present",
        Shape::Borrowed,
    ),
    (
        "std::path::Path::try_exists",
        "eitri::fs::exists",
        Shape::Borrowed,
    ),
    (
        "std::path::Path::is_dir",
        "eitri::fs::is_dir",
        Shape::Borrowed,
    ),
    (
        "std::path::Path::is_file",
        "eitri::fs::is_file",
        Shape::Borrowed,
    ),
    (
        "std::path::Path::is_symlink",
        "eitri::fs::is_symlink",
        Shape::Borrowed,
    ),
    (
        "std::path::Path::metadata",
        "eitri::fs::metadata",
        Shape::Borrowed,
    ),
    (
        "std::path::Path::symlink_metadata",
        "eitri::fs::symlink_metadata",
        Shape::Borrowed,
    ),
    (
        "std::path::Path::canonicalize",
        "eitri::fs::canonicalize",
        Shape::Borrowed,
    ),
    (
        "std::path::Path::read_dir",
        "eitri::fs::read_dir",
        Shape::Borrowed,
    ),
    (
        "std::path::Path::read_link",
        "eitri::fs::read_link",
        Shape::Borrowed,
    ),
    (
        "std::thread::JoinHandle::join",
        "saman::join",
        Shape::Method,
    ),
    (
        "std::sync::mpsc::Receiver::recv",
        "saman::recv",
        Shape::Borrowed,
    ),
    (
        "std::sync::mpsc::Receiver::recv_timeout",
        "saman::recv_timeout",
        Shape::Borrowed,
    ),
];

/// The rule.
pub struct Paths;

impl Rule for Paths {
    fn name(&self) -> &'static str {
        "paths"
    }

    fn lints(&self) -> &[&'static str] {
        &[
            "clippy::disallowed_methods",
            "unused_imports",
            "clippy::needless_borrow",
            "clippy::needless_borrows_for_generic_args",
        ]
    }

    fn clippy_fix(&self) -> bool {
        false
    }

    /// An import that one feature set uses is not unused: it goes only when no scope reads it.
    fn every_scope(&self) -> &[&'static str] {
        &["unused_imports"]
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
            "clippy::disallowed_methods" => banned(d, file, &lines),
            "clippy::needless_borrow" | "clippy::needless_borrows_for_generic_args" => {
                borrowed(d, file, &lines)
            }
            "unused_imports" => unused_import(d, file, &lines),
            _ => Outcome::Skip,
        }
    }
}

fn edit(d: &Diag, range: Range<usize>, text: impl Into<String>) -> Edit {
    Edit {
        file: d.file.clone(),
        range,
        text: text.into(),
    }
}

/// The macro bodies that read as expressions are visited too (`assert!(std::fs::metadata(p).is_ok())`).
fn macro_args(m: &syn::Macro) -> Vec<Expr> {
    let parse = syn::punctuated::Punctuated::<Expr, syn::Token![,]>::parse_terminated;
    m.parse_body_with(parse)
        .map(|args| args.into_iter().collect())
        .unwrap_or_default()
}

/// The call at a diagnostic of a banned path.
struct Calls<'a> {
    lines: &'a Lines<'a>,
    d: &'a Diag,
    at: Range<usize>,
    new: &'static str,
    shape: Shape,
    found: Option<Vec<Edit>>,
}

impl<'ast> Visit<'ast> for Calls<'_> {
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        for e in macro_args(m) {
            self.visit_expr(&e);
        }
    }

    fn visit_expr_call(&mut self, c: &'ast ExprCall) {
        if self.found.is_none()
            && self.shape == Shape::Path
            && let Expr::Path(p) = &*c.func
            && self.lines.range(p.span()) == self.at
        {
            self.found = Some(vec![edit(self.d, self.at.clone(), self.new)]);
        }
        visit::visit_expr_call(self, c);
    }

    fn visit_expr_method_call(&mut self, m: &'ast ExprMethodCall) {
        let name = self.lines.range(m.method.span());
        let whole = self.lines.range(m.span());
        if self.found.is_none()
            && self.shape != Shape::Path
            && (name.start == self.at.start || whole == self.at)
        {
            let receiver = self.lines.range(m.receiver.span());
            let open_end = self.lines.range(m.paren_token.span.open()).end;
            let close_start = self.lines.range(m.paren_token.span.close()).start;
            let amp = if self.shape == Shape::Borrowed {
                "&"
            } else {
                ""
            };
            let args = self.lines.text()[open_end..close_start].trim();
            let tail = if args.is_empty() {
                ")".to_string()
            } else {
                format!(", {args})")
            };
            self.found = Some(vec![
                edit(
                    self.d,
                    receiver.start..receiver.start,
                    format!("{}({amp}", self.new),
                ),
                edit(self.d, receiver.end..whole.end, tail),
            ]);
        }
        visit::visit_expr_method_call(self, m);
    }
}

/// `clippy::disallowed_methods` at a call of a banned path: the call of the owner's function.
fn banned(d: &Diag, file: &syn::File, lines: &Lines<'_>) -> Outcome {
    let Some(path) = d.message.split('`').nth(1) else {
        return Outcome::Skip;
    };
    // the other standards' paths (a clock, a spawn) are other rules' sites
    let Some(&(_, new, shape)) = FORMS.iter().find(|(old, _, _)| *old == path) else {
        return Outcome::Skip;
    };
    let mut c = Calls {
        lines,
        d,
        at: d.byte_start..d.byte_end,
        new,
        shape,
        found: None,
    };
    c.visit_file(file);
    match c.found {
        Some(edits) => Outcome::Edit(edits),
        None => Outcome::Report(format!(
            "`{path}` is not called here (a function value, or a call the syntax does not show): use `{new}` by hand"
        )),
    }
}

/// The argument at a diagnostic of `needless_borrow`, in a call of `saman::recv` or `saman::recv_timeout`.
struct Borrows<'a> {
    lines: &'a Lines<'a>,
    at: Range<usize>,
    found: bool,
}

impl<'ast> Visit<'ast> for Borrows<'_> {
    fn visit_macro(&mut self, m: &'ast syn::Macro) {
        for e in macro_args(m) {
            self.visit_expr(&e);
        }
    }

    fn visit_expr_call(&mut self, c: &'ast ExprCall) {
        if let Expr::Path(p) = &*c.func {
            let segs: Vec<String> = p
                .path
                .segments
                .iter()
                .map(|s| s.ident.to_string())
                .collect();
            // the calls this rule writes with a borrowed receiver
            let recv = FORMS.iter().any(|(_, new, shape)| {
                *shape == Shape::Borrowed
                    && segs.len() >= 2
                    && new.rsplit("::").zip(segs.iter().rev()).all(|(a, b)| a == b)
            });
            if recv && c.args.iter().any(|a| self.lines.range(a.span()) == self.at) {
                self.found = true;
            }
        }
        visit::visit_expr_call(self, c);
    }
}

/// `clippy::needless_borrow` at the `&` of a receiver that is a reference already: the `&` goes.
fn borrowed(d: &Diag, file: &syn::File, lines: &Lines<'_>) -> Outcome {
    let at = d.byte_start..d.byte_end;
    let text = &lines.text()[at.clone()];
    if !text.starts_with('&') || text.starts_with("&mut") {
        return Outcome::Skip;
    }
    let mut b = Borrows {
        lines,
        at: at.clone(),
        found: false,
    };
    b.visit_file(file);
    if b.found {
        Outcome::Edit(vec![edit(d, at.start..at.start + 1, "")])
    } else {
        // not the receiver of a call this rule wrote: another lint's business
        Outcome::Skip
    }
}

/// The `use` that holds the span of an unused import, and what removes it.
struct Imports<'a> {
    lines: &'a Lines<'a>,
    at: Range<usize>,
    found: Option<Range<usize>>,
}

/// Whether INNER lies in OUTER.
fn within(inner: &Range<usize>, outer: &Range<usize>) -> bool {
    outer.start <= inner.start && inner.end <= outer.end
}

impl Imports<'_> {
    /// The bytes that take the leaf at `self.at` out of TREE, a tree of an item whose own bytes are WHOLE: the leaf of a
    /// group with its comma, or the whole item when nothing else is left in it.
    fn plan(&self, tree: &UseTree, whole: &Range<usize>) -> Option<Range<usize>> {
        let range = self.lines.range(tree.span());
        if !within(&self.at, &range) {
            return None;
        }
        match tree {
            UseTree::Group(g) => {
                let items: Vec<Range<usize>> =
                    g.items.iter().map(|t| self.lines.range(t.span())).collect();
                for (i, t) in g.items.iter().enumerate() {
                    if items[i] == self.at {
                        return Some(if items.len() == 1 {
                            whole.clone()
                        } else if i + 1 < items.len() {
                            items[i].start..items[i + 1].start
                        } else {
                            items[i - 1].end..items[i].end
                        });
                    }
                    if let Some(found) = self.plan(t, whole) {
                        return Some(found);
                    }
                }
                None
            }
            UseTree::Path(p) => self.plan(&p.tree, whole),
            _ => None,
        }
    }

    /// WHOLE as the edit removes it: the `use` and the line it is alone on.
    fn line_of(&self, whole: Range<usize>) -> Range<usize> {
        let text = self.lines.text();
        let line_start = text[..whole.start].rfind('\n').map_or(0, |i| i + 1);
        let line_end = text[whole.end..]
            .find('\n')
            .map_or(text.len(), |i| whole.end + i + 1);
        let alone = text[line_start..whole.start].trim().is_empty()
            && text[whole.end..line_end].trim().is_empty();
        if alone { line_start..line_end } else { whole }
    }
}

impl<'ast> Visit<'ast> for Imports<'_> {
    fn visit_item_use(&mut self, i: &'ast ItemUse) {
        let whole = self.lines.range(i.span());
        if self.found.is_none() && within(&self.at, &whole) {
            let tree = self.lines.range(i.tree.span());
            let plan = if self.at == tree {
                Some(whole.clone())
            } else {
                self.plan(&i.tree, &whole)
            };
            self.found = plan.map(|r| if r == whole { self.line_of(r) } else { r });
        }
        visit::visit_item_use(self, i);
    }
}

/// `unused_imports` at an import: the leaf goes, or the whole `use` when it was the only one.
fn unused_import(d: &Diag, file: &syn::File, lines: &Lines<'_>) -> Outcome {
    let mut v = Imports {
        lines,
        at: d.byte_start..d.byte_end,
        found: None,
    };
    v.visit_file(file);
    match v.found {
        Some(range) => Outcome::Edit(vec![edit(d, range, "")]),
        None => Outcome::Report("the unused import is not in the file's syntax".into()),
    }
}
