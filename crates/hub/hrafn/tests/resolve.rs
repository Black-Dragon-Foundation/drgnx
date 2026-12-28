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
        let (def, col) = def_at(b, crate::set(b), "src/a.rs", text, 3, None, None).unwrap();
        assert_eq!(
            (def.name.as_str(), def.definer.as_deref(), col),
            ("go", Some("A"), 12)
        );
        assert!(
            def_at(b, crate::set(b), "src/a.rs", text, 4, None, None).is_err(),
            "no definition"
        );
        assert!(
            def_at(b, crate::set(b), "src/a.rs", text, 6, None, None).is_err(),
            "inline module"
        );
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

/// Two crates of one workspace: `x` (package `my-lib`, with LIB in its manifest) holds `helper`, `y` depends on it as
/// DEP says and holds USES.
fn two_crates(lib: &str, root: &str, dep: &str, uses: &str) -> Texts {
    view(&[
        ("Cargo.toml", "[workspace]\nmembers = [\"x\", \"y\"]\n"),
        (
            "x/Cargo.toml",
            &format!("[package]\nname = \"my-lib\"\n{lib}"),
        ),
        ("x/src/lib.rs", root),
        ("x/src/a.rs", "pub fn helper() {}\n"),
        (
            "y/Cargo.toml",
            &format!("[package]\nname = \"y\"\n[dependencies]\n{dep}\n"),
        ),
        ("y/src/lib.rs", uses),
    ])
}

const DEP: &str = "my-lib = { path = \"../x\" }";

/// The sites of `helper` in the other crate and in the crate's root: each line, and whether it is proven.
fn of_other(v: &Texts) -> Vec<(String, u32, bool)> {
    let mut out = Vec::new();
    saman::entry(|b| {
        let sites = uses_of(b, crate::set(b), v, &free("x/src/a.rs", "helper")).unwrap();
        out = spots(&sites)
            .into_iter()
            .map(|(p, l, ok)| (p.to_owned(), l, ok))
            .collect();
    })
    .unwrap();
    out
}

fn proven(path: &str, line: u32) -> (String, u32, bool) {
    (path.to_owned(), line, true)
}

fn unproven(path: &str, line: u32) -> (String, u32, bool) {
    (path.to_owned(), line, false)
}

/// The name of the definition's crate (its package's, `-` as `_`) starts a path from another crate of the workspace.
#[test]
fn a_path_from_the_crates_name_is_proven() {
    let v = two_crates(
        "",
        "pub mod a;\n",
        DEP,
        "use my_lib::a::helper;\n\npub fn run() {\n    helper();\n    my_lib::a::helper();\n}\n",
    );
    assert_eq!(
        of_other(&v),
        [
            proven("y/src/lib.rs", 1),
            proven("y/src/lib.rs", 4),
            proven("y/src/lib.rs", 5)
        ]
    );
}

/// The manifest's `[lib] name` is the crate's name where it has one, and then the package's name is not.
#[test]
fn a_lib_name_is_the_crates_name() {
    let v = two_crates(
        "[lib]\nname = \"real\"\n",
        "pub mod a;\n",
        DEP,
        "pub fn run() {\n    real::a::helper();\n    my_lib::a::helper();\n}\n",
    );
    assert_eq!(
        of_other(&v),
        [proven("y/src/lib.rs", 2), unproven("y/src/lib.rs", 3)]
    );
}

/// A dependency that the using crate renames is not proven, under either name, also when the workspace renames it.
#[test]
fn a_renamed_dependency_is_not_proven() {
    let uses = "pub fn run() {\n    other::a::helper();\n    my_lib::a::helper();\n}\n";
    let v = two_crates(
        "",
        "pub mod a;\n",
        "other = { path = \"../x\", package = \"my-lib\" }",
        uses,
    );
    assert_eq!(
        of_other(&v),
        [unproven("y/src/lib.rs", 2), unproven("y/src/lib.rs", 3)]
    );
    let mut v = two_crates("", "pub mod a;\n", "other = { workspace = true }", uses);
    v.0.insert(
        "Cargo.toml".into(),
        "[workspace]\nmembers = [\"x\", \"y\"]\n[workspace.dependencies]\nother = { path = \"x\", package = \"my-lib\" }\n"
            .into(),
    );
    assert_eq!(
        of_other(&v),
        [unproven("y/src/lib.rs", 2), unproven("y/src/lib.rs", 3)]
    );
    // another crate under the definition's name hides it
    let v = two_crates(
        "",
        "pub mod a;\n",
        "my-lib = { path = \"../z\", package = \"z\" }",
        "pub fn run() {\n    my_lib::a::helper();\n}\n",
    );
    assert_eq!(of_other(&v), [unproven("y/src/lib.rs", 2)]);
}

/// A path through a `pub use` of the definition reaches it, from another crate and from the same one; a `use` that is
/// not `pub` gives other crates no path.
#[test]
fn a_path_through_a_re_export_is_proven() {
    let uses = "pub fn run() {\n    my_lib::helper();\n}\n";
    let v = two_crates("", "pub mod a;\npub use a::helper;\n", DEP, uses);
    assert_eq!(
        of_other(&v),
        [proven("x/src/lib.rs", 2), proven("y/src/lib.rs", 2)]
    );
    let v = two_crates("", "pub mod a;\nuse a::helper;\n", DEP, uses);
    assert_eq!(
        of_other(&v),
        [proven("x/src/lib.rs", 2), unproven("y/src/lib.rs", 2)]
    );
    let mut v = two_crates("", "pub mod a;\npub mod b;\npub use a::helper;\n", DEP, "");
    v.0.insert(
        "x/src/b.rs".into(),
        "pub fn run() {\n    crate::helper();\n}\n".into(),
    );
    assert_eq!(
        of_other(&v),
        [proven("x/src/b.rs", 2), proven("x/src/lib.rs", 3)]
    );
}

/// TEXT after one `add_use`, or `-` when nothing changed.
fn added(b: &saman::Blocking, text: &str, item: &str) -> String {
    hrafn::resolve::add_use(b, crate::set(b), "src/a.rs", text, item)
        .unwrap()
        .unwrap_or_else(|| "-".to_owned())
}

fn removed(b: &saman::Blocking, text: &str, item: &str) -> String {
    hrafn::resolve::remove_use(b, crate::set(b), "src/a.rs", text, item)
        .unwrap()
        .unwrap_or_else(|| "-".to_owned())
}

/// An added import goes into the declaration of its module, and gets a line of its own only when there is none.
#[test]
fn an_added_import_joins_an_existing_use_group() {
    saman::entry(|b| {
        for (before, item, after) in [
            ("use a::b::{X, Y};\n", "a::b::C", "use a::b::{X, Y, C};\n"),
            ("use a::b::X;\n", "a::b::C as D", "use a::b::{X, C as D};\n"),
            (
                "use a::b::{\n    X,\n    Y,\n};\n",
                "a::b::C",
                "use a::b::{\n    X,\n    Y,\n    C,\n};\n",
            ),
            (
                "//! Doc.\n\nuse x::Y;\n\nfn f() {}\n",
                "a::C",
                "//! Doc.\n\nuse x::Y;\nuse a::C;\n\nfn f() {}\n",
            ),
            (
                "//! Doc.\nfn f() {}\n",
                "a::C",
                "//! Doc.\nuse a::C;\nfn f() {}\n",
            ),
            // a `pub use` is what the file gives to others: it takes no private name
            ("pub use a::X;\n", "a::C", "pub use a::X;\nuse a::C;\n"),
            ("use a::{b, C};\n", "a::C", "-"),
        ] {
            assert_eq!(added(b, before, item), after, "{item} into {before}");
        }
        let taken = hrafn::resolve::add_use(b, crate::set(b), "src/a.rs", "use x::C;\n", "a::C");
        assert!(taken.unwrap_err().to_string().contains("another thing"));
    })
    .unwrap();
}

#[test]
fn a_removed_import_takes_its_braces_or_its_line_with_it() {
    saman::entry(|b| {
        for (before, item, after) in [
            ("use a::{B, C, D};\n", "a::C", "use a::{B, D};\n"),
            ("use a::{B, C};\n", "C", "use a::B;\n"),
            ("use a::{self, C};\n", "C", "use a;\n"),
            ("use a::C;\nfn f() {}\n", "a::C", "fn f() {}\n"),
            ("#[cfg(test)]\nuse a::C;\nfn f() {}\n", "C", "fn f() {}\n"),
            ("use a::{b::{C}, D};\n", "a::b::C", "use a::D;\n"),
            ("use a::C;\n", "x::C", "-"),
        ] {
            assert_eq!(removed(b, before, item), after, "{item} out of {before}");
        }
    })
    .unwrap();
}

/// An import is unused when nothing outside the declarations names it; one that may be a trait is not proven.
#[test]
fn only_an_import_that_is_surely_no_trait_is_proven_unused() {
    saman::entry(|b| {
        let text = "use std::fmt::Write;\nuse std::mem::take;\nuse crate::b::Made;\nuse crate::b::Given;\n\
            use crate::b::Kept;\nuse crate::b::Linked;\nuse crate::b::SIZE;\npub use crate::b::Shown;\n\
            /// See [`Linked`].\nfn f(_: Kept) {\n    println!(\"{SIZE}\");\n}\n// Made\n";
        let v = view(&[
            ("src/a.rs", text),
            (
                "src/b.rs",
                "pub struct Made;\npub trait Given {}\npub struct Kept;\npub struct Linked;\n",
            ),
        ]);
        let unused = hrafn::resolve::unused_uses(b, crate::set(b), &v, "src/a.rs", text).unwrap();
        let got: Vec<(&str, u32, bool)> = unused
            .iter()
            .map(|u| (u.name.as_str(), u.line, u.proven))
            .collect();
        assert_eq!(
            got,
            [
                ("Write", 1, false),
                ("take", 2, true),
                ("Made", 3, true),
                ("Given", 4, false),
            ]
        );
    })
    .unwrap();
}

/// A child module reaches the private imports of its parent through `super`.
#[test]
fn an_import_that_a_child_module_names_is_used() {
    saman::entry(|b| {
        let text = "use std::mem::take;\nmod child;\n";
        let v = view(&[
            ("src/a.rs", text),
            (
                "src/a/child.rs",
                "use super::*;\nfn f() {\n    take(&mut 0);\n}\n",
            ),
        ]);
        let unused = hrafn::resolve::unused_uses(b, crate::set(b), &v, "src/a.rs", text).unwrap();
        assert_eq!(unused, []);
    })
    .unwrap();
}
