//! The `state-owner` rule (prevention A, docs/develop/standards/state.md "State types"): a state type that standards.toml
//! declares (`[[state_type]]`) has one module, and Rust's privacy holds every write of it there. The rule checks the shape
//! that makes this true, so no call site needs to be read:
//!
//! 1. the type is a struct defined at the top level of its `file`, and the file holds no child module but its tests;
//! 2. none of its fields is `pub` or `pub(..)`;
//! 3. a method of its own `impl` that changes it (takes `&mut self`, or `self` and gives `Self`) is private or named in
//!    `writers`, and no trait `impl` of it in the file changes it;
//! 4. each name in `writers` is a function of the file (a method of the type, or a free function such as a pure `step`).
//!
//! Rule `act-then-record` (prevention C): a function that a row's `only_from` names is called in its file only inside
//! its one caller (`set_control` only in `acted`: the record changes only after the act took).
//!
//! A row's findings are the table's own (always enforced): the row is the declaration that this type has one owner.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::Deserialize;
use syn::spanned::Spanned;
use syn::visit::{self, Visit};

use super::Finding;

/// The rule's name.
pub const RULE: &str = "state-owner";

/// `[[state_type]]`: a state type with one owner module and its writers.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StateType {
    /// The type's name.
    #[serde(rename = "type")]
    pub ty: String,
    /// Its one module, relative to the repository.
    pub file: String,
    /// The only functions that may change it from outside the module.
    #[serde(default)]
    pub writers: Vec<String>,
    /// Functions of the file that only one other function of it may call (rule `act-then-record`): the name of each,
    /// with the one caller (`set_control = "acted"`: the record changes only after the act took).
    #[serde(default)]
    pub only_from: BTreeMap<String, String>,
}

/// The rule of [`StateType::only_from`].
pub const CALLS_RULE: &str = "act-then-record";

/// The findings of ROWS, each file's text read by READ (none: it cannot be read).
pub fn check(rows: &[StateType], read: &mut dyn FnMut(&str) -> Option<String>) -> Vec<Finding> {
    let mut out = Vec::new();
    for row in rows {
        let finding = |line: usize, message: String| Finding {
            file: PathBuf::from(&row.file),
            line,
            id: "state".into(),
            rule: RULE.into(),
            message: format!("`{}`: {message}", row.ty),
            krate: None,
        };
        let Some(text) = read(&row.file) else {
            out.push(finding(1, "its file cannot be read".into()));
            continue;
        };
        let file = match syn::parse_file(&text) {
            Ok(f) => f,
            Err(e) => {
                out.push(finding(1, format!("its file does not parse: {e}")));
                continue;
            }
        };
        out.extend(
            shape(&file, row)
                .into_iter()
                .map(|(line, m)| finding(line, m)),
        );
        out.extend(
            calls(&file, &row.only_from)
                .into_iter()
                .map(|(line, m)| Finding {
                    rule: CALLS_RULE.into(),
                    ..finding(line, m)
                }),
        );
    }
    out
}

/// Each call in FILE of a function that ONLY_FROM names, made outside its one caller: (line, why).
fn calls(file: &syn::File, only_from: &BTreeMap<String, String>) -> Vec<(usize, String)> {
    struct Calls<'a> {
        only_from: &'a BTreeMap<String, String>,
        fns: Vec<String>,
        tests: u32,
        out: Vec<(usize, String)>,
    }
    impl Calls<'_> {
        fn called(&mut self, ident: &syn::Ident) {
            let name = ident.to_string();
            let Some(caller) = self.only_from.get(&name) else {
                return;
            };
            if self.tests == 0 && !self.fns.iter().any(|f| f == caller) {
                let line = line_of(ident);
                self.out.push((
                    line,
                    format!("`{name}` is called outside `{caller}`, its one caller"),
                ));
            }
        }
    }
    impl<'ast> Visit<'ast> for Calls<'_> {
        fn visit_item_fn(&mut self, f: &'ast syn::ItemFn) {
            let test = is_test(&f.attrs);
            self.tests += u32::from(test);
            self.fns.push(f.sig.ident.to_string());
            visit::visit_item_fn(self, f);
            self.fns.pop();
            self.tests -= u32::from(test);
        }
        fn visit_impl_item_fn(&mut self, f: &'ast syn::ImplItemFn) {
            let test = is_test(&f.attrs);
            self.tests += u32::from(test);
            self.fns.push(f.sig.ident.to_string());
            visit::visit_impl_item_fn(self, f);
            self.fns.pop();
            self.tests -= u32::from(test);
        }
        fn visit_item_mod(&mut self, m: &'ast syn::ItemMod) {
            let test = is_test(&m.attrs);
            self.tests += u32::from(test);
            visit::visit_item_mod(self, m);
            self.tests -= u32::from(test);
        }
        fn visit_expr_method_call(&mut self, c: &'ast syn::ExprMethodCall) {
            self.called(&c.method);
            visit::visit_expr_method_call(self, c);
        }
        fn visit_expr_call(&mut self, c: &'ast syn::ExprCall) {
            if let syn::Expr::Path(p) = &*c.func
                && let Some(seg) = p.path.segments.last()
            {
                self.called(&seg.ident);
            }
            visit::visit_expr_call(self, c);
        }
    }
    let mut v = Calls {
        only_from,
        fns: Vec::new(),
        tests: 0,
        out: Vec::new(),
    };
    v.visit_file(file);
    v.out
}

/// What is wrong with FILE as ROW's owner module: (line, why).
fn shape(file: &syn::File, row: &StateType) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    let items: Vec<&syn::Item> = file
        .items
        .iter()
        .filter(|i| !is_test(attrs_of(i)))
        .collect();
    for i in &items {
        if let syn::Item::Mod(m) = i {
            out.push((
                line_of(m),
                format!(
                    "its module has a child module `{}`, which could write its private fields",
                    m.ident
                ),
            ));
        }
    }
    let mut defined = false;
    for i in &items {
        match i {
            syn::Item::Struct(s) if s.ident == row.ty => {
                defined = true;
                for f in &s.fields {
                    if !matches!(f.vis, syn::Visibility::Inherited) {
                        out.push((
                            line_of(f),
                            "a public field: only its module may change it (give a reader)".into(),
                        ));
                    }
                }
            }
            syn::Item::Enum(e) if e.ident == row.ty => {
                defined = true;
                out.push((
                    line_of(e),
                    "an enum's fields are public: hold it in a struct with a private field".into(),
                ));
            }
            _ => {}
        }
    }
    if !defined {
        out.push((
            1,
            "the type is not defined at the top level of its file".into(),
        ));
    }
    let mut fns: Vec<String> = Vec::new();
    for i in &items {
        match i {
            syn::Item::Fn(f) => fns.push(f.sig.ident.to_string()),
            syn::Item::Impl(im) if self_type_is(&im.self_ty, &row.ty) => {
                for it in &im.items {
                    let syn::ImplItem::Fn(f) = it else { continue };
                    if is_test(&f.attrs) {
                        continue;
                    }
                    fns.push(f.sig.ident.to_string());
                    if !changes_self(&f.sig) {
                        continue;
                    }
                    let name = f.sig.ident.to_string();
                    if im.trait_.is_some() {
                        out.push((
                            line_of(f),
                            format!("the trait method `{name}` changes it outside its writers"),
                        ));
                    } else if !matches!(f.vis, syn::Visibility::Inherited)
                        && !row.writers.contains(&name)
                    {
                        out.push((
                            line_of(f),
                            format!(
                                "`{name}` changes it and is public, but is not one of its writers"
                            ),
                        ));
                    }
                }
            }
            _ => {}
        }
    }
    for w in row.writers.iter().filter(|w| !fns.contains(w)) {
        out.push((1, format!("its writer `{w}` is no function of its file")));
    }
    out
}

/// Whether SIG changes its receiver: `&mut self`, or `self` by value that gives `Self` back.
fn changes_self(sig: &syn::Signature) -> bool {
    let Some(syn::FnArg::Receiver(r)) = sig.inputs.first() else {
        return false;
    };
    if r.reference.is_some() {
        return r.mutability.is_some();
    }
    matches!(&sig.output, syn::ReturnType::Type(_, t) if matches!(&**t, syn::Type::Path(p) if p.path.is_ident("Self")))
}

/// Whether T names the type NAME (its last segment).
fn self_type_is(t: &syn::Type, name: &str) -> bool {
    matches!(t, syn::Type::Path(p) if p.path.segments.last().is_some_and(|s| s.ident == name))
}

fn attrs_of(i: &syn::Item) -> &[syn::Attribute] {
    match i {
        syn::Item::Mod(m) => &m.attrs,
        syn::Item::Struct(s) => &s.attrs,
        syn::Item::Enum(e) => &e.attrs,
        syn::Item::Fn(f) => &f.attrs,
        syn::Item::Impl(im) => &im.attrs,
        _ => &[],
    }
}

/// Whether ATTRS hold `#[test]`, `#[cfg(test)]` or `#[cfg(any(test, feature = "test-support"))]`: code that no release
/// build holds (a crate's `test-support` feature is for its tests and its dependents' tests only).
fn is_test(attrs: &[syn::Attribute]) -> bool {
    attrs.iter().any(|a| {
        a.path().is_ident("test")
            || (a.path().is_ident("cfg")
                && a.meta.require_list().is_ok_and(|l| {
                    let cfg: String = l.tokens.to_string().split_whitespace().collect();
                    cfg == "test" || cfg == "any(test,feature=\"test-support\")"
                }))
    })
}

fn line_of(node: &impl Spanned) -> usize {
    node.span().start().line
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(writers: &[&str]) -> StateType {
        StateType {
            ty: "Fit".into(),
            file: "f.rs".into(),
            writers: writers.iter().map(|w| w.to_string()).collect(),
            only_from: BTreeMap::new(),
        }
    }

    // [D] (prevention C) the record's writer is called only by the helper that acts first: a call in the helper (or in a
    // closure inside it) passes, one in another function is a finding, one in a test is not
    #[test]
    fn a_writer_called_outside_its_one_caller_is_a_finding() {
        let src = "impl S { fn set_control(&mut self) {}
                fn acted(&mut self) { let f = |s: &mut S| s.set_control(); f(self); self.set_control(); }
                fn freeze(&mut self) { self.set_control() } }
            #[cfg(test)] mod tests { fn t(s: &mut S) { s.set_control() } }";
        let only = BTreeMap::from([("set_control".to_string(), "acted".to_string())]);
        let got = calls(&syn::parse_file(src).unwrap(), &only);
        assert_eq!(got.len(), 1, "{got:?}");
        assert!(got[0].1.contains("outside `acted`"), "{got:?}");
        assert_eq!(got[0].0, 3, "the call in `freeze`");
    }

    fn findings(src: &str, writers: &[&str]) -> Vec<String> {
        shape(&syn::parse_file(src).unwrap(), &row(writers))
            .into_iter()
            .map(|(_, m)| m)
            .collect()
    }

    // [D] the shape that holds every write in the module: private fields, the changing methods private or writers, a free
    // writer, readers and constructors public, tests in a child module
    #[test]
    fn an_owned_type_passes() {
        let src = "pub struct Fit { n: u32 }
            impl Fit { pub fn new() -> Self { Fit { n: 0 } } pub fn n(&self) -> u32 { self.n }
                pub fn hit(&mut self) { self.bump() } fn bump(&mut self) { self.n += 1 }
                #[cfg(any(test, feature = \"test-support\"))] pub fn with_n(self, n: u32) -> Self { Fit { n } } }
            pub fn step(f: &Fit) -> Fit { let mut g = Fit { n: f.n }; g.bump(); g }
            #[cfg(test)] mod tests {}";
        assert_eq!(findings(src, &["hit", "step"]), Vec::<String>::new());
    }

    // [D] each way out of the module is a finding: a public field, a public changing method that is not a writer, a trait
    // method that changes it, a child module, a stale writer
    #[test]
    fn each_way_out_of_the_module_is_a_finding() {
        let src = "pub struct Fit { pub n: u32 }
            impl Fit { pub fn hit(&mut self) {} pub fn with(self) -> Self { self } }
            impl std::ops::AddAssign for Fit { fn add_assign(&mut self, _o: Fit) {} }
            mod inner {}";
        let got = findings(src, &["gone"]);
        for want in [
            "a public field",
            "`hit` changes it",
            "`with` changes it",
            "the trait method `add_assign`",
            "child module `inner`",
            "writer `gone`",
        ] {
            assert!(got.iter().any(|m| m.contains(want)), "{want}: {got:?}");
        }
    }

    // [D] a type that is not in its file, or is an enum, is a finding
    #[test]
    fn a_missing_type_or_an_enum_is_a_finding() {
        assert!(findings("pub struct Other;", &[])[0].contains("not defined"));
        assert!(findings("pub enum Fit { A }", &[])[0].contains("an enum"));
    }
}
