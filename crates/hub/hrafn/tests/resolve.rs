//! The resolver (`hrafn::resolve`): the uses of a definition that the module tree proves, and the ones it cannot.
//!
//! test-pattern: pure (D): texts in a view that the test holds, the tests' grammars parse them, nothing waits.

use hrafn::resolve::{AmbiguousWhy, DefRef, Site, Texts, unresolved, uses_of};
use std::collections::BTreeMap;

fn view(files: &[(&str, &str)]) -> Texts {
    Texts(
        files
            .iter()
            .map(|(p, t)| ((*p).to_owned(), (*t).to_owned()))
            .collect::<BTreeMap<_, _>>(),
    )
}

/// A use of a function through `use crate::a::helper;` is proven, at the use item and at the call.
#[test]
fn a_use_through_an_import_is_proven() {
    saman::entry(|b| {
        let v = view(&[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/a.rs", "pub fn helper() {}\n"),
            (
                "src/b.rs",
                "use crate::a::helper;\n\npub fn run() {\n    helper();\n}\n",
            ),
        ]);
        let def = DefRef {
            path: "src/a.rs".into(),
            name: "helper".into(),
            definer: None,
        };
        let sites = uses_of(b, crate::set(b), &v, &def).unwrap();
        let proven: Vec<(&str, u32)> = sites
            .iter()
            .filter_map(|s| match s {
                Site::Proven { path, line, .. } => Some((path.as_str(), *line)),
                Site::Ambiguous { .. } => None,
            })
            .collect();
        assert_eq!(proven, [("src/b.rs", 1), ("src/b.rs", 4)], "{sites:?}");
        assert_eq!(sites.len(), 2, "no other site: {sites:?}");
    })
    .unwrap();
}

/// `a.go()` and `c.go()` call a method of one name on two types: the resolver has no receiver types, so it proves neither
/// and names the reason, and never calls the other type's definition a use.
#[test]
fn a_method_of_the_same_name_on_another_type_is_ambiguous() {
    saman::entry(|b| {
        let v = view(&[
            ("src/a.rs", "pub struct A;\nimpl A {\n    pub fn go(&self) {}\n}\n"),
            ("src/c.rs", "pub struct C;\nimpl C {\n    pub fn go(&self) {}\n}\n"),
            (
                "src/b.rs",
                "use crate::a::A;\nuse crate::c::C;\n\npub fn run(a: A, c: C) {\n    a.go();\n    c.go();\n}\n",
            ),
        ]);
        let def = DefRef {
            path: "src/a.rs".into(),
            name: "go".into(),
            definer: Some("A".into()),
        };
        let sites = uses_of(b, crate::set(b), &v, &def).unwrap();
        assert_eq!(
            sites,
            vec![
                Site::Ambiguous {
                    path: "src/b.rs".into(),
                    line: 5,
                    why: AmbiguousWhy::SameNameOtherType
                },
                Site::Ambiguous {
                    path: "src/b.rs".into(),
                    line: 6,
                    why: AmbiguousWhy::SameNameOtherType
                },
            ]
        );
    })
    .unwrap();
}

/// A call of a name that the file does not define, import or get through a glob, and no file of the view defines, is
/// unresolved at its line; the names that resolve are not listed.
#[test]
fn a_call_of_a_name_that_nothing_defines_is_unresolved() {
    saman::entry(|b| {
        let v = view(&[
            ("src/a.rs", "pub fn helper() {}\n"),
            ("src/b.rs", "use crate::a::helper;\n\nfn own() {}\n"),
        ]);
        let text = "use crate::a::helper;\n\nfn own() {}\n\npub fn run() {\n    helper();\n    own();\n    missing_fn();\n}\n";
        let got = unresolved(b, crate::set(b), &v, "src/b.rs", text).unwrap();
        assert_eq!(got, [(8, "missing_fn".to_owned())]);
    })
    .unwrap();
}
