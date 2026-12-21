//! test-pattern: pure (D) property: a unit's output key is equal only when the fixed part, the scheme, what the unit's view
//! shows of the tree and the digests of its programs are equal; an edit moves exactly the keys of the units whose view
//! shows the edited path.

use proptest::prelude::*;

use super::*;
use crate::passkey::{self, Extras, UnitDef};

const STAGE_FILE: &str = ".config/nextest.toml";

fn units_of(masks: &[u8]) -> Vec<UnitDef> {
    masks
        .iter()
        .enumerate()
        .map(|(i, m)| UnitDef {
            name: format!("u{i}"),
            dir: format!("crates/u{i}"),
            deps: (0..i)
                .filter(|j| m & (1 << j) != 0)
                .map(|j| format!("u{j}"))
                .collect(),
        })
        .collect()
}

fn closure_of(units: &[UnitDef], name: &str) -> BTreeSet<String> {
    passkey::closure(units, &Extras::default(), name)
}

fn tree_of(units: &[UnitDef]) -> Vec<TreeFile> {
    let mut files: Vec<TreeFile> = units
        .iter()
        .enumerate()
        .map(|(i, u)| TreeFile::new(format!("{}/src/lib.rs", u.dir), 0o100644, format!("b{i}")))
        .collect();
    files.push(TreeFile::new(STAGE_FILE, 0o100644, "n0"));
    files
}

fn programs_of(units: &[UnitDef]) -> UnitPrograms {
    let mut p = UnitPrograms::default();
    for (i, u) in units.iter().enumerate() {
        p.by_unit.insert(
            u.name.clone(),
            vec![
                Program {
                    kind: ProgramKind::Test,
                    path: format!("target/debug/deps/{}-test", u.name),
                    sha256: format!("t{i}"),
                },
                Program {
                    kind: ProgramKind::Bin,
                    path: format!("target/debug/{}", u.name),
                    sha256: format!("x{i}"),
                },
            ],
        );
    }
    p
}

fn spec_of(u: &UnitDef) -> ViewSpec {
    ViewSpec {
        unit: u.name.clone(),
        folder: u.dir.clone(),
        extra: vec![],
        git: false,
        stage_files: vec![STAGE_FILE.to_string()],
    }
}

/// The output key of every unit, with the fixed part FIXED and the scheme SCHEME.
fn keys_of(
    units: &[UnitDef],
    files: &[TreeFile],
    programs: &UnitPrograms,
    fixed: &str,
) -> BTreeMap<String, String> {
    units
        .iter()
        .map(|u| {
            let view = resolve_view(&spec_of(u), programs, &closure_of(units, &u.name));
            let parts = output_key("s1", fixed, &view, files, &[], None).expect("a key");
            (u.name.clone(), parts.key)
        })
        .collect()
}

fn graph() -> impl Strategy<Value = Vec<u8>> {
    (2usize..6).prop_flat_map(|n| prop::collection::vec(any::<u8>(), n))
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Case {
    fixed: u8,
    scheme: u8,
    blob: u8,
    sha: u8,
}

fn case() -> impl Strategy<Value = Case> {
    (0u8..2, 0u8..2, 0u8..2, 0u8..2).prop_map(|(fixed, scheme, blob, sha)| Case {
        fixed,
        scheme,
        blob,
        sha,
    })
}

fn key_of(c: &Case) -> Option<KeyParts> {
    let units = units_of(&[0]);
    let mut files = tree_of(&units);
    files[0].blob = format!("b{}", c.blob);
    let mut programs = programs_of(&units);
    programs.by_unit.get_mut("u0").expect("u0")[0].sha256 = format!("t{}", c.sha);
    let view = resolve_view(&spec_of(&units[0]), &programs, &closure_of(&units, "u0"));
    output_key(
        &scheme(&format!("w{}", c.scheme)),
        &format!("f{}", c.fixed),
        &view,
        &files,
        &[],
        None,
    )
}

proptest! {
    // two keys are equal only when the fixed part, the scheme, the view and the programs are all equal
    #[test]
    fn a_hit_needs_every_key_part_equal(a in case(), b in case()) {
        let (ka, kb) = (key_of(&a).expect("a key"), key_of(&b).expect("a key"));
        prop_assert_eq!(ka.key == kb.key, a == b, "{:?} {:?}", ka, kb);
        prop_assert_eq!(ka.fixed == kb.fixed, a.fixed == b.fixed);
        prop_assert_eq!(ka.scheme == kb.scheme, a.scheme == b.scheme);
        prop_assert_eq!(ka.view == kb.view, a.blob == b.blob);
        prop_assert_eq!(ka.programs == kb.programs, a.sha == b.sha);
    }

    // one edit (a tree file, a test program or a non-test program) moves exactly the keys of the units whose view
    // shows it: the unit's own folder and test program, and the non-test programs of the closure
    #[test]
    fn an_edit_misses_only_the_units_whose_view_shows_it(
        masks in graph(), kind in 0u8..3, at in any::<u8>(),
    ) {
        let units = units_of(&masks);
        let k = at as usize % units.len();
        let (files, programs) = (tree_of(&units), programs_of(&units));
        let was = keys_of(&units, &files, &programs, "f1");
        prop_assert_eq!(was.len(), units.len());
        let (mut files2, mut programs2) = (files.clone(), programs.clone());
        let expected: BTreeSet<String> = match kind {
            0 => {
                files2[k].blob = "edited".into();
                BTreeSet::from([units[k].name.clone()])
            }
            1 => {
                programs2.by_unit.get_mut(&units[k].name).expect("unit")[0].sha256 = "edited".into();
                BTreeSet::from([units[k].name.clone()])
            }
            _ => {
                programs2.by_unit.get_mut(&units[k].name).expect("unit")[1].sha256 = "edited".into();
                units
                    .iter()
                    .filter(|u| closure_of(&units, &u.name).contains(&units[k].name))
                    .map(|u| u.name.clone())
                    .collect()
            }
        };
        let now = keys_of(&units, &files2, &programs2, "f1");
        let changed: BTreeSet<String> = units
            .iter()
            .filter(|u| was[&u.name] != now[&u.name])
            .map(|u| u.name.clone())
            .collect();
        prop_assert_eq!(changed, expected);
        // a record then a lookup at the same inputs is a hit
        prop_assert_eq!(keys_of(&units, &files, &programs, "f1"), was);
    }

    // a change of the content of any one entry of a resolved view changes the key; a change outside the view does not
    #[test]
    fn the_key_covers_every_resolved_entry(data in any::<bool>(), docs in any::<bool>(), helper in any::<bool>()) {
        let units = units_of(&[0]);
        let mut files = tree_of(&units);
        files.push(TreeFile::new("crates/u0/tests/t.rs", 0o100644, "b9"));
        files.push(TreeFile::new("data/x.txt", 0o100644, "d1"));
        files.push(TreeFile::new("docs/a.md", 0o100644, "m1"));
        files.push(TreeFile::new("docs/b.md", 0o100644, "m2"));
        files.push(TreeFile::new("other/y.txt", 0o100644, "o1"));
        let mut programs = programs_of(&units);
        programs.by_unit.get_mut("u0").expect("u0").push(Program {
            kind: ProgramKind::Out,
            path: "target/debug/build/u0-1/out".into(),
            sha256: "o0".into(),
        });
        let mut spec = spec_of(&units[0]);
        if data {
            spec.extra.push(ViewPath::Tree("data/x.txt".into()));
        }
        if docs {
            spec.extra.push(ViewPath::Tree("docs".into()));
        }
        if helper {
            spec.extra.push(ViewPath::Output("target/debug/helper".into()));
        }
        let view = resolve_view(&spec, &programs, &closure_of(&units, "u0"));
        prop_assert!(view.tree.contains(&"crates/u0".to_string()), "{:?}", view);
        prop_assert!(view.tree.contains(&STAGE_FILE.to_string()), "{:?}", view);
        let digests: Vec<(String, String)> = view
            .outputs
            .iter()
            .map(|p| (p.clone(), format!("g-{p}")))
            .collect();
        let key = |view: &UnitView, files: &[TreeFile], digests: &[(String, String)]| {
            output_key("s1", "f1", view, files, digests, None).expect("a key").key
        };
        let base = key(&view, &files, &digests);
        let mut checked = 0;
        for entry in &view.tree {
            for (i, t) in files.iter().enumerate() {
                let inside = t.path == *entry || t.path.starts_with(&format!("{entry}/"));
                if inside {
                    let mut f = files.clone();
                    f[i].blob.push('x');
                    prop_assert_ne!(&key(&view, &f, &digests), &base, "tree {}", t.path);
                    checked += 1;
                }
            }
        }
        for i in 0..digests.len() {
            let mut d = digests.clone();
            d[i].1.push('x');
            prop_assert_ne!(&key(&view, &files, &d), &base, "output {}", d[i].0);
            checked += 1;
        }
        for i in 0..view.exes.len() {
            let mut v = view.clone();
            v.exes[i].1.push('x');
            prop_assert_ne!(&key(&v, &files, &digests), &base, "exe {}", v.exes[i].0);
            checked += 1;
        }
        prop_assert!(checked >= 4, "only {} entries were checked", checked);
        // a file the view does not show is in no key
        let mut f = files.clone();
        f.last_mut().expect("a file").blob.push('x');
        prop_assert_eq!(key(&view, &f, &digests), base);
    }
}

// the same tree and the same programs always give one key, so a record is found again
#[test]
fn the_same_tree_and_programs_always_hit() {
    let units = units_of(&[0, 1]);
    let (files, programs) = (tree_of(&units), programs_of(&units));
    let mut store = BTreeSet::new();
    for (unit, key) in keys_of(&units, &files, &programs, "f1") {
        assert!(!key.is_empty());
        store.insert((unit, key));
    }
    let again = keys_of(&units, &files, &programs, "f1");
    assert_eq!(again.len(), 2);
    for (unit, key) in again {
        assert!(store.contains(&(unit, key)), "a lookup at the same inputs");
    }
}

// M1: a non-test program of a unit outside the closure is in no view and in no key
#[test]
fn non_test_programs_come_from_the_closure_only() {
    // u1 uses u0; u2 is unrelated
    let units = units_of(&[0, 0b1, 0]);
    let (files, programs) = (tree_of(&units), programs_of(&units));
    let view = resolve_view(&spec_of(&units[1]), &programs, &closure_of(&units, "u1"));
    let paths: BTreeSet<&str> = view.exes.iter().map(|(p, _)| p.as_str()).collect();
    assert_eq!(
        paths,
        BTreeSet::from([
            "target/debug/deps/u1-test",
            "target/debug/u1",
            "target/debug/u0"
        ]),
        "its own programs and the bin of its closure: no test of u0, nothing of u2"
    );
    let was = keys_of(&units, &files, &programs, "f1");
    let mut other = programs.clone();
    other.by_unit.get_mut("u2").expect("u2")[1].sha256 = "edited".into();
    other.by_unit.get_mut("u2").expect("u2")[0].sha256 = "edited".into();
    let now = keys_of(&units, &files, &other, "f1");
    assert_eq!(now["u1"], was["u1"]);
    assert_eq!(now["u0"], was["u0"]);
    assert_ne!(now["u2"], was["u2"]);
}

// `git = true` adds the commit id of the job's tree: two trees with equal files and other commits differ only for it
#[test]
fn git_true_adds_the_commit_id() {
    let units = units_of(&[0]);
    let (files, programs) = (tree_of(&units), programs_of(&units));
    let plain = resolve_view(&spec_of(&units[0]), &programs, &closure_of(&units, "u0"));
    let git = resolve_view(
        &ViewSpec {
            git: true,
            ..spec_of(&units[0])
        },
        &programs,
        &closure_of(&units, "u0"),
    );
    assert!(git.git && !plain.git);
    let key =
        |v: &UnitView, c: &str| output_key("s1", "f1", v, &files, &[], Some(c)).map(|p| p.key);
    assert!(key(&plain, "c1").is_some_and(|k| !k.is_empty()));
    assert_eq!(key(&plain, "c1"), key(&plain, "c2"));
    assert_ne!(key(&git, "c1"), key(&git, "c2"));
    assert_ne!(key(&git, "c1"), key(&plain, "c1"));
    assert_eq!(
        output_key("s1", "f1", &git, &files, &[], None),
        None,
        "git without a commit id"
    );
}

// an output entry of a view with no digest gives no key
#[test]
fn an_output_entry_without_a_digest_gives_no_key() {
    let view = UnitView {
        unit: "u0".into(),
        outputs: vec!["target/debug/helper".into()],
        ..UnitView::default()
    };
    assert_eq!(output_key("s1", "f1", &view, &[], &[], None), None);
    let digests = [("target/debug/helper".to_string(), "h1".to_string())];
    assert!(output_key("s1", "f1", &view, &[], &digests, None).is_some());
}

#[test]
fn the_tree_key_differs_per_tree_and_unit() {
    let key = tree_key("s1", "f1", "t1", "u0");
    assert_eq!(key.len(), 64);
    assert_eq!(key, tree_key("s1", "f1", "t1", "u0"));
    assert_ne!(key, tree_key("s1", "f1", "t2", "u0"));
    assert_ne!(key, tree_key("s1", "f1", "t1", "u1"));
    assert_ne!(key, tree_key("s1", "f2", "t1", "u0"));
}

#[test]
fn a_scheme_change_misses_every_key() {
    assert_eq!(scheme("a").len(), 64);
    assert_eq!(scheme("a"), scheme("a"));
    assert_ne!(scheme("a"), scheme("b"));
    let units = units_of(&[0]);
    let (files, programs) = (tree_of(&units), programs_of(&units));
    let view = resolve_view(&spec_of(&units[0]), &programs, &closure_of(&units, "u0"));
    let out = |s: &str| {
        output_key(s, "f1", &view, &files, &[], None)
            .expect("a key")
            .key
    };
    assert_ne!(out(&scheme("a")), out(&scheme("b")));
    assert_ne!(
        tree_key(&scheme("a"), "f1", "t1", "u0"),
        tree_key(&scheme("b"), "f1", "t1", "u0")
    );
}
