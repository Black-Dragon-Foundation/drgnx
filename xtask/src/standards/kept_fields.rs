//! The `kept-names-each-field` rule: a view says what comes back after a start in one function, `kept`, which gives a
//! `Kept`. It takes the view apart with the name of each field, so a new field does not compile until its writer says
//! whether it is kept. A `..` there would hide the new field, and a function that does not take `self` apart would too.

use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::one_caller::test_attr;
use super::scan::Hit;

/// The rule's name.
pub const RULE: &str = "kept-names-each-field";

/// The functions `kept` of FILE that do not name each field of their view: one hit for each place.
pub fn check(file: &syn::File) -> Vec<Hit> {
    let mut v = V::default();
    v.visit_file(file);
    v.out
}

#[derive(Default)]
struct V {
    out: Vec<Hit>,
}

impl<'ast> Visit<'ast> for V {
    fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
        if !test_attr(&m.attrs) {
            visit::visit_item_mod(self, m);
        }
    }
    fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
        if f.sig.ident == "kept" && f.sig.receiver().is_some() && gives_kept(&f.sig.output) {
            let mut body = Body::default();
            body.visit_block(&f.block);
            let mut hit = |line: usize, message: &str| {
                self.out.push(Hit {
                    line,
                    id: "state".into(),
                    rule: RULE.into(),
                    message: message.into(),
                });
            };
            for line in &body.rests {
                hit(
                    *line,
                    "`..` in `kept` hides a new field: name each one, with `_` for one that is not kept",
                );
            }
            if !body.takes_self {
                let line = f.sig.span().start().line;
                hit(
                    line,
                    "`kept` takes the view apart with the name of each field (`let View { a, b: _ } = self`)",
                );
            }
        }
        visit::visit_impl_item_fn(self, f);
    }
}

/// Whether OUTPUT is `Kept`, whatever its path.
fn gives_kept(output: &syn::ReturnType) -> bool {
    let syn::ReturnType::Type(_, ty) = output else {
        return false;
    };
    let syn::Type::Path(p) = &**ty else {
        return false;
    };
    p.path.segments.last().is_some_and(|s| s.ident == "Kept")
}

#[derive(Default)]
struct Body {
    /// The lines of each `..` in a pattern.
    rests: Vec<usize>,
    /// A `let` takes `self` apart by its fields.
    takes_self: bool,
}

impl<'ast> Visit<'ast> for Body {
    fn visit_local(&mut self, l: &'ast syn::Local) {
        let of_self = l
            .init
            .as_ref()
            .is_some_and(|i| matches!(&*i.expr, syn::Expr::Path(p) if p.path.is_ident("self")));
        self.takes_self |= of_self && matches!(l.pat, syn::Pat::Struct(_));
        visit::visit_local(self, l);
    }
    // the rest of a struct, of a tuple and of a slice are this one node
    fn visit_pat_rest(&mut self, r: &'ast syn::PatRest) {
        self.rests.push(r.span().start().line);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(code: &str) -> Vec<usize> {
        let hits = check(&syn::parse_file(code).unwrap());
        assert!(hits.iter().all(|h| h.rule == RULE));
        hits.iter().map(|h| h.line).collect()
    }

    // [D] pure: a `..` in any pattern of the function is a finding, whatever the path of `Kept` is
    #[test]
    fn a_rest_in_kept_is_a_finding() {
        let code = "impl View { fn kept(&self) -> places::Kept {
            let View { a, .. } = self;
            let (x, ..) = a;
            Kept::Nothing } }";
        assert_eq!(lines(code), [2, 3]);
    }

    // [D] pure: a function that reads the fields it knows of does not see a new one
    #[test]
    fn a_kept_that_does_not_take_the_view_apart_is_a_finding() {
        assert_eq!(
            lines("impl View { fn kept(&self) -> Kept { of(self.a) } }"),
            [1]
        );
    }

    // [D] pure: each field has its name; another function, another type and a test may have a rest
    #[test]
    fn a_kept_with_each_field_is_right() {
        let code = "impl View { fn kept(&self) -> Kept { let View { a, b: _ } = self; of(a) }
            fn other(&self) -> Kept { let View { a, .. } = self; of(a) } }
            impl Row { fn kept(&self) -> usize { let Row { n, .. } = self; *n } }
            #[cfg(test)] mod tests { impl T { fn kept(&self) -> Kept { let T { a, .. } = self; of(a) } } }";
        assert_eq!(lines(code), Vec::<usize>::new());
    }
}
