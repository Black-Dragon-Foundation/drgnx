//! The resolver (`hrafn::resolve`): the uses of a definition that the module tree proves, and the ones it cannot.
//!
//! test-pattern: pure (D): texts in a view that the test holds, the tests' grammars parse them, nothing waits.

use hrafn::resolve::{AmbiguousWhy, DefRef, Site, Texts, def_at, unresolved, uses_of};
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

fn free(path: &str, name: &str) -> DefRef {
    DefRef {
        path: path.into(),
        name: name.into(),
        definer: None,
    }
}

fn spots(sites: &[Site]) -> Vec<(&str, u32, bool)> {
    sites
        .iter()
        .map(|s| match s {
            Site::Proven { path, line, .. } => (path.as_str(), *line, true),
            Site::Ambiguous { path, line, .. } => (path.as_str(), *line, false),
        })
        .collect()
}

/// A function that is handed on as a value, or named by its path with no call, is a use: none is left out.
#[test]
fn a_function_used_as_a_value_or_through_a_path_is_a_site() {
    saman::entry(|b| {
        let v = view(&[
            ("src/a.rs", "pub fn helper(_: u8) {}\n"),
            (
                "src/b.rs",
                "use crate::a::helper;\n\npub fn run() {\n    [1].into_iter().for_each(helper);\n    let f = crate::a::helper;\n    f(1);\n}\n",
            ),
        ]);
        let sites = uses_of(b, crate::set(b), &v, &free("src/a.rs", "helper")).unwrap();
        assert_eq!(
            spots(&sites),
            [("src/b.rs", 1, true), ("src/b.rs", 4, true), ("src/b.rs", 5, true)],
            "{sites:?}"
        );
    })
    .unwrap();
}

/// A type in a signature and before `::` is a use of the type.
#[test]
fn a_type_in_a_signature_is_a_site() {
    saman::entry(|b| {
        let v = view(&[
            ("src/a.rs", "pub struct Job;\n"),
            (
                "src/b.rs",
                "use crate::a::Job;\n\npub fn run(j: Job) -> Vec<Job> {\n    let _ = Job::default();\n    vec_of(j)\n}\n",
            ),
        ]);
        let sites = uses_of(b, crate::set(b), &v, &free("src/a.rs", "Job")).unwrap();
        assert_eq!(
            spots(&sites),
            [
                ("src/b.rs", 1, true),
                ("src/b.rs", 3, true),
                ("src/b.rs", 3, true),
                ("src/b.rs", 4, true)
            ],
            "{sites:?}"
        );
    })
    .unwrap();
}

/// A local of the same name may hide the function: its uses in that file are not proven.
#[test]
fn a_local_of_the_same_name_makes_a_use_ambiguous() {
    saman::entry(|b| {
        let v = view(&[(
            "src/a.rs",
            "pub fn helper() {}\n\npub fn run(helper: fn()) {\n    helper();\n}\n",
        )]);
        let sites = uses_of(b, crate::set(b), &v, &free("src/a.rs", "helper")).unwrap();
        assert!(!sites.is_empty(), "the call is listed");
        assert!(
            sites.iter().all(|s| matches!(s, Site::Ambiguous { .. })),
            "{sites:?}"
        );
    })
    .unwrap();
}

/// An import under another name: the name in its path is the use; the calls of the other name are not.
#[test]
fn an_aliased_import_is_a_site_at_its_path_only() {
    saman::entry(|b| {
        let v = view(&[
            ("src/a.rs", "pub fn helper() {}\n"),
            (
                "src/b.rs",
                "use crate::a::helper as aid;\n\npub fn run() {\n    aid();\n}\n",
            ),
        ]);
        let sites = uses_of(b, crate::set(b), &v, &free("src/a.rs", "helper")).unwrap();
        assert_eq!(
            sites,
            vec![Site::Proven {
                path: "src/b.rs".into(),
                line: 1,
                col: 15
            }]
        );
    })
    .unwrap();
}

/// The line of a definition names it, with the type that holds it; a definition in an inline module is refused.
#[test]
fn the_line_of_a_definition_names_it() {
    saman::entry(|b| {
        let text = "pub struct A;\nimpl A {\n    pub fn go(&self) {}\n}\nmod inner {\n    pub fn deep() {}\n}\n";
        let (def, col) = def_at(b, crate::set(b), "src/a.rs", text, 3).unwrap();
        assert_eq!(
            (def.name.as_str(), def.definer.as_deref(), col),
            ("go", Some("A"), 12)
        );
        assert!(def_at(b, crate::set(b), "src/a.rs", text, 4).is_err(), "no definition");
        assert!(def_at(b, crate::set(b), "src/a.rs", text, 6).is_err(), "inline module");
    })
    .unwrap();
}

/// Only what the text decides is proven: a path to the type, and `self` and `Self` in the type's own `impl`. A method on
/// a value is not, also when no other type of the project has the name; a string that holds the name is no use.
#[test]
fn a_method_on_a_value_is_not_proven() {
    saman::entry(|b| {
        let v = view(&[
            (
                "src/a.rs",
                "pub struct A;\nimpl A {\n    pub fn go(&self) {}\n    pub fn twice(&self) {\n        self.go();\n        Self::go(self);\n    }\n}\n",
            ),
            (
                "src/b.rs",
                "use crate::a::A;\n\npub fn run(a: A) {\n    a.go();\n    A::go(&a);\n    log(\"go\");\n}\n",
            ),
            ("src/c.rs", "pub fn run(x: other::A) {\n    other::A::go(&x);\n}\n"),
        ]);
        let def = DefRef {
            path: "src/a.rs".into(),
            name: "go".into(),
            definer: Some("A".into()),
        };
        let sites = uses_of(b, crate::set(b), &v, &def).unwrap();
        assert_eq!(
            spots(&sites),
            [
                ("src/a.rs", 5, true),
                ("src/a.rs", 6, true),
                ("src/b.rs", 4, false),
                ("src/b.rs", 5, true),
                ("src/c.rs", 2, false)
            ],
            "{sites:?}"
        );
    })
    .unwrap();
}

/// Rust names no method through `value.name` without a call, so a field of the method's name is no use of it; a call
/// with type arguments is one.
#[test]
fn a_field_of_the_methods_name_is_not_a_use() {
    saman::entry(|b| {
        let v = view(&[
            (
                "src/a.rs",
                "pub struct A;\nimpl A {\n    pub fn size(&self) {}\n}\n",
            ),
            (
                "src/b.rs",
                "struct B {\n    size: u8,\n}\n\nfn run(b: B, a: crate::a::A) {\n    let B { size } = B { size: 1 };\n    let _ = b.size + size;\n    a.size::<u8>();\n    assert!(a.size() > size);\n    debug!(size, b.size, A::size);\n    debug!(size, b.size);\n}\n",
            ),
        ]);
        let def = DefRef {
            path: "src/a.rs".into(),
            name: "size".into(),
            definer: Some("A".into()),
        };
        let sites = uses_of(b, crate::set(b), &v, &def).unwrap();
        let lines: Vec<u32> = spots(&sites).iter().map(|s| s.1).collect();
        // in a macro too: only `.size(` and `::size` can be the method
        assert_eq!(lines, [8, 9, 10], "{sites:?}");
    })
    .unwrap();
}

/// `crate::` in another crate is that crate: its uses are not proven to be of this one.
#[test]
fn a_crate_path_in_another_crate_is_not_proven() {
    saman::entry(|b| {
        let v = view(&[
            ("x/src/a.rs", "pub fn helper() {}\n"),
            (
                "y/src/b.rs",
                "use crate::a::helper;\n\npub fn run() {\n    helper();\n    crate::a::helper();\n}\n",
            ),
        ]);
        let sites = uses_of(b, crate::set(b), &v, &free("x/src/a.rs", "helper")).unwrap();
        assert_eq!(
            spots(&sites),
            [
                ("y/src/b.rs", 1, false),
                ("y/src/b.rs", 4, false),
                ("y/src/b.rs", 5, false)
            ],
            "{sites:?}"
        );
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
                    col: 7,
                    why: AmbiguousWhy::SameNameOtherType
                },
                Site::Ambiguous {
                    path: "src/b.rs".into(),
                    line: 6,
                    col: 7,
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
