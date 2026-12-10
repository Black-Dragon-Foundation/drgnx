//! The repo map and the usages (`hrafn::map`): the most-referenced definitions within a token budget, and where a
//! name is used, in a view.
//!
//! test-pattern: pure (D): the store thread answers in order, nothing here has a clock or a timeout.

use hrafn::map::{MapAsk, repo_map, usages};
use hrafn::{CodeStore, DoorKind, FileRow, Listed, Scope, TreeId, View, classify, refresh};
use std::collections::HashMap;
use std::io;

const CORE: &str = "\
pub fn core_engine_start() {
    core_engine_start();
}

fn restart() {
    core_engine_start();
}
";

const A: &str = "\
fn a_handler() {
    core_engine_start();
    helper_alpha_one();
}
";

const B: &str = "\
fn b_handler() {
    core_engine_start();
}
";

const HELPERS: &str = "pub fn helper_alpha_one() {}\n";

const TEST: &str = "\
fn core_test() {
    core_engine_start();
    core_engine_start();
}
";

const BASE: &[(&str, &str)] = &[
    ("src/core.rs", CORE),
    ("src/a.rs", A),
    ("src/b.rs", B),
    ("src/helpers.rs", HELPERS),
    ("tests/core_test.rs", TEST),
];

fn listed(path: &str, text: &str) -> Listed {
    let (lang, class) = classify(path, text.as_bytes());
    Listed {
        path: path.into(),
        blob: format!("b-{path}-{}", text.len()),
        class,
        lang,
        generated: false,
        embed: true,
        size: text.len() as u64,
        digest: None,
        parsed: true,
    }
}

async fn index(s: &CodeStore, files: &[(String, String)]) {
    let l: Vec<Listed> = files.iter().map(|(p, t)| listed(p, t)).collect();
    let texts: HashMap<String, String> = files.iter().cloned().collect();
    refresh(
        s,
        &l,
        &hrafn::read_with(move |_, p| {
            texts
                .get(p)
                .map(|t| t.as_bytes().to_vec())
                .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
        }),
        &[],
    )
    .await
    .unwrap();
}

fn owned(files: &[(&str, &str)]) -> Vec<(String, String)> {
    files
        .iter()
        .map(|(p, t)| (p.to_string(), t.to_string()))
        .collect()
}

async fn store() -> (tempfile::TempDir, CodeStore, TreeId) {
    let dir = tempfile::tempdir().unwrap();
    let s = crate::open_store_on(&dir.path().join("code.db"))
        .await
        .unwrap();
    index(&s, &owned(BASE)).await;
    let t = s
        .tree_open("t", "/w/t", "/g/t", DoorKind::Cli)
        .await
        .unwrap();
    (dir, s, t)
}

/// TREE's version of PATH with TEXT, as the overlay writes it.
async fn put(s: &CodeStore, t: TreeId, path: &str, text: &str) {
    let l = listed(path, text);
    let (l2, bytes) = (l.clone(), text.as_bytes().to_vec());
    let (chunks, symbols, refs) =
        crate::on_class(move |b| hrafn::index::built_refs(b, crate::set(b), &l2, &bytes)).await;
    let row = FileRow {
        path: path.into(),
        blob: Some(l.blob.clone()),
        class: l.class.as_str().into(),
        lang: l.lang.as_str().into(),
        generated: false,
        size: l.size,
        indexed_at: 1,
        parsed: true,
    };
    s.write_file_with_refs(View::Tree(t), row, chunks, symbols, refs)
        .await
        .unwrap();
}

fn ask(budget: usize) -> MapAsk {
    MapAsk {
        budget,
        focus: vec![],
        names: vec![],
        all: false,
    }
}

fn paths(m: &hrafn::map::RepoMap) -> Vec<&str> {
    m.files.iter().map(|f| f.path.as_str()).collect()
}

#[test]
fn the_map_lists_the_most_referenced_definitions() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let m = repo_map(&s, View::Base, &ask(2000)).await.unwrap();
        assert_eq!(paths(&m)[0], "src/core.rs", "{}", m.text);
        assert!(m.text.starts_with("src/core.rs:\n"), "{}", m.text);
        assert!(
            m.text.contains("   1│ pub fn core_engine_start()"),
            "{}",
            m.text
        );
        assert!(
            !m.text.contains("tests/"),
            "scope code leaves tests out:\n{}",
            m.text
        );
        assert_eq!(m.files_total, 4, "the code files");
        let last = m.text.lines().last().unwrap();
        assert_eq!(
            last,
            format!(
                "map: {} files of 4, ~{} tokens (estimate), budget 2,000",
                m.files.len(),
                m.tokens
            )
        );
        assert_eq!(m.tokens, m.text.chars().count().div_ceil(4));
    })
}

/// Forty files in a chain, each defining a long function the next one calls: more than any small budget holds.
fn chain() -> Vec<(String, String)> {
    (0..40)
        .map(|i| {
            (
                format!("src/m{i:02}.rs"),
                format!(
                    "pub fn module_function_number_{i}(first_argument: u32, second_argument: &str) -> u32 {{\n    module_function_number_{}(1, \"x\")\n}}\n",
                    (i + 1) % 40
                ),
            )
        })
        .collect()
}

#[test]
fn the_map_keeps_to_its_budget_and_grows_with_it() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        index(&s, &chain()).await;
        let mut rows = 0;
        for budget in [256, 512, 1024, 4000] {
            let m = repo_map(&s, View::Base, &ask(budget)).await.unwrap();
            assert!(m.tokens <= budget, "{budget}: {}", m.tokens);
            assert_eq!(m.tokens, m.text.chars().count().div_ceil(4));
            let n: usize = m.files.iter().map(|f| f.defs.len()).sum();
            assert!(n > rows || n == 40, "{budget}: {n} rows after {rows}");
            rows = n;
        }
        assert_eq!(rows, 40, "a large budget holds every definition");
    })
}

/// Focus on a.rs: what it calls comes first, and a.rs itself is not listed.
#[test]
fn focus_files_callees_come_first() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let plain = repo_map(&s, View::Base, &ask(2000)).await.unwrap();
        let focus = MapAsk {
            focus: vec!["src/a.rs".into()],
            ..ask(2000)
        };
        let m = repo_map(&s, View::Base, &focus).await.unwrap();
        assert!(!paths(&m).contains(&"src/a.rs"), "{}", m.text);
        let at = |m: &hrafn::map::RepoMap, p: &str| paths(m).iter().position(|x| *x == p);
        // unfocused, core.rs (used by everyone) leads; focused on a.rs, its two callees are the first two
        assert_eq!(at(&plain, "src/core.rs"), Some(0), "{}", plain.text);
        assert!(at(&m, "src/helpers.rs").unwrap() <= 1, "{}", m.text);
        assert!(at(&m, "src/core.rs").unwrap() <= 1, "{}", m.text);
        // a name the request gives ranks its definitions higher
        let named = MapAsk {
            names: vec!["helper_alpha_one".into()],
            ..ask(2000)
        };
        let m = repo_map(&s, View::Base, &named).await.unwrap();
        assert_eq!(paths(&m)[0], "src/helpers.rs", "{}", m.text);
    })
}

/// A tree's map shows its own new file and never a file it removed.
#[test]
fn a_worktree_map_is_its_own() {
    saman::block_on_current(async {
        let (_d, s, t) = store().await;
        put(&s, t, "src/new.rs", "pub fn new_tree_function() {}\n").await;
        put(
            &s,
            t,
            "src/a.rs",
            "fn a_handler() {\n    new_tree_function();\n    core_engine_start();\n}\n",
        )
        .await;
        s.write_file(
            View::Tree(t),
            FileRow::tombstone("src/helpers.rs"),
            vec![],
            vec![],
        )
        .await
        .unwrap();
        let m = repo_map(&s, View::Tree(t), &ask(2000)).await.unwrap();
        assert!(paths(&m).contains(&"src/new.rs"), "{}", m.text);
        assert!(!m.text.contains("helpers"), "{}", m.text);
        let base = repo_map(&s, View::Base, &ask(2000)).await.unwrap();
        assert!(!base.text.contains("new.rs"), "{}", base.text);
    })
}

/// A struct field, a constant and a function called through its path are names too: each has its definition and its
/// uses (a field read, a struct literal's field and its shorthand; a constant as a value and inside a macro; a call as
/// `module::name()` and inside `assert!`). A method call is one use, not two.
#[test]
fn usages_of_fields_constants_and_path_calls_are_found() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let files = [
            (
                "src/spec.rs",
                "pub struct EngineSpec {\n    pub keep_warm: bool,\n}\n\npub const OUTSIDE_TOOLS: &[&str] = &[\"a\"];\n\npub fn outside_names() -> usize {\n    OUTSIDE_TOOLS.len()\n}\n",
            ),
            (
                "src/start.rs",
                "fn start(s: &EngineSpec) -> bool {\n    s.keep_warm\n}\n\nfn make(keep_warm: bool) -> EngineSpec {\n    EngineSpec { keep_warm }\n}\n",
            ),
            (
                "src/make.rs",
                "fn cold() -> EngineSpec {\n    EngineSpec { keep_warm: false }\n}\n\nfn count() -> usize {\n    crate::spec::outside_names() + OUTSIDE_TOOLS.len()\n}\n",
            ),
            (
                "src/check.rs",
                "fn check() {\n    assert!(spec::outside_names() > 0);\n    let v = vec![OUTSIDE_TOOLS];\n    v.first().unwrap().len();\n    v.first().unwrap().len();\n}\n",
            ),
        ];
        index(&s, &owned(&files)).await;
        let places = |u: &hrafn::map::Usages| -> Vec<(String, u32, u32)> {
            u.usages
                .iter()
                .map(|x| (x.path.clone(), x.line, x.n))
                .collect()
        };
        let u = usages(&s, View::Base, "keep_warm", Scope::All, 20)
            .await
            .unwrap();
        assert_eq!(u.defined.len(), 1, "{:?}", u.defined);
        assert_eq!(u.defined[0].path, "src/spec.rs");
        assert_eq!(u.defined[0].kind, "field");
        let got = places(&u);
        assert!(got.contains(&("src/start.rs".into(), 2, 2)), "{got:?}");
        assert!(got.contains(&("src/make.rs".into(), 2, 1)), "{got:?}");
        let u = usages(&s, View::Base, "OUTSIDE_TOOLS", Scope::All, 20)
            .await
            .unwrap();
        assert_eq!(u.defined.len(), 1, "{:?}", u.defined);
        let got = places(&u);
        for p in ["src/spec.rs", "src/make.rs", "src/check.rs"] {
            assert!(got.iter().any(|g| g.0 == p), "{p}: {got:?}");
        }
        let u = usages(&s, View::Base, "outside_names", Scope::All, 20)
            .await
            .unwrap();
        let got = places(&u);
        for p in ["src/make.rs", "src/check.rs"] {
            assert!(got.iter().any(|g| g.0 == p), "{p}: {got:?}");
        }
        let u = usages(&s, View::Base, "first", Scope::All, 20)
            .await
            .unwrap();
        assert_eq!(
            places(&u),
            [("src/check.rs".to_string(), 4, 2)],
            "one use per call"
        );
    })
}

/// The shapes Hrafn missed on drgnx's own tree (batch 3): a field set by assignment and read through a nested field
/// (`spec.ubatch = 16`, `self.spec.ubatch as usize`), and a function called through its module's path in a method of an
/// impl and inside a closure (`engine_limits::vram_need_mib(…)`).
#[test]
fn usages_through_assignments_nested_fields_and_path_calls_in_closures() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let files = [
            (
                "src/engine_limits.rs",
                "pub fn vram_need_mib(bytes: u64, ctx: u32) -> u64 {\n    bytes + u64::from(ctx)\n}\n",
            ),
            (
                "src/engine.rs",
                "pub struct EngineSpec {\n    pub ubatch: u32,\n}\n\npub struct LocalEngine {\n    spec: EngineSpec,\n}\n\nimpl LocalEngine {\n    async fn start(&self, need: u32) -> u64 {\n        let fits = |ctx: u32| {\n            let mib = engine_limits::vram_need_mib(1, ctx);\n            mib\n        };\n        fits(need)\n    }\n\n    async fn hold(&self, ctx: u32) -> u64 {\n        let need = engine_limits::vram_need_mib(2, ctx);\n        need + self.spec.ubatch as u64\n    }\n}\n",
            ),
            (
                "tests/rows.rs",
                "fn row() {\n    let mut spec = spec();\n    spec.ubatch = 16;\n}\n",
            ),
        ];
        index(&s, &owned(&files)).await;
        // every line a place names (a file's place lists its first eight)
        let lines = |u: &hrafn::map::Usages| -> Vec<(String, u32)> {
            u.usages
                .iter()
                .flat_map(|x| x.lines.iter().map(|l| (x.path.clone(), *l)))
                .collect()
        };
        let u = usages(&s, View::Base, "ubatch", Scope::All, 20)
            .await
            .unwrap();
        assert_eq!(u.defined.len(), 1, "{:?}", u.defined);
        let got = lines(&u);
        assert!(
            got.contains(&("src/engine.rs".into(), 20)),
            "the nested read: {got:?}"
        );
        assert!(
            got.contains(&("tests/rows.rs".into(), 3)),
            "the assignment: {got:?}"
        );
        let u = usages(&s, View::Base, "vram_need_mib", Scope::All, 20)
            .await
            .unwrap();
        assert_eq!(u.defined.len(), 1, "{:?}", u.defined);
        let got = lines(&u);
        assert!(
            got.contains(&("src/engine.rs".into(), 12)),
            "in the closure: {got:?}"
        );
        assert!(
            got.contains(&("src/engine.rs".into(), 19)),
            "in the method: {got:?}"
        );
    })
}

/// The shapes the work-tracking builder found missing (batch 4): a type is used where it is named as a type (a return
/// type, a struct literal through its module, a generic argument) and as a path's qualifier; `Type::name` asks for the
/// uses through that path alone (`TreeSpec::main(…)`, not every `main`); a constant through its path and a function
/// called through its module stay found.
#[test]
fn usages_of_types_and_qualified_names_are_found() {
    saman::block_on_current(async {
        let dir = tempfile::tempdir().unwrap();
        let s = crate::open_store_on(&dir.path().join("code.db"))
            .await
            .unwrap();
        let files = [
            (
                "src/wire.rs",
                "pub struct ConclusionSource {\n    pub path: Option<String>,\n}\n\npub struct TreeSpec {\n    pub root: String,\n}\n\nimpl TreeSpec {\n    pub fn main(root: &str) -> TreeSpec {\n        TreeSpec { root: root.to_string() }\n    }\n}\n\npub fn main() {}\n\npub const SETTINGS_ARE_THE_USERS: &str = \"settings are the user's\";\n",
            ),
            (
                "src/conclusions.rs",
                "use crate::wire;\n\nfn wire_source(p: &str) -> wire::ConclusionSource {\n    wire::ConclusionSource { path: Some(p.into()) }\n}\n\nfn all(v: Vec<ConclusionSource>) -> usize {\n    v.len()\n}\n",
            ),
            (
                "src/methods.rs",
                "fn open(root: &str) -> usize {\n    let spec = TreeSpec::main(root);\n    main();\n    spec.root.len()\n}\n",
            ),
            (
                "src/evidence.rs",
                "async fn record() -> &'static str {\n    crate::flakes::on_evidence(1).await;\n    crate::wire::SETTINGS_ARE_THE_USERS\n}\n",
            ),
            (
                "src/flakes.rs",
                "pub async fn on_evidence(n: u32) -> u32 {\n    n\n}\n",
            ),
            (
                "src/more.rs",
                "impl crate::wire::TreeSpec {\n    pub fn build() -> u32 {\n        1\n    }\n}\n",
            ),
        ];
        index(&s, &owned(&files)).await;
        let lines = |u: &hrafn::map::Usages| -> Vec<(String, Vec<u32>)> {
            u.usages
                .iter()
                .map(|x| (x.path.clone(), x.lines.clone()))
                .collect()
        };
        let u = usages(&s, View::Base, "ConclusionSource", Scope::All, 20)
            .await
            .unwrap();
        assert_eq!(u.defined.len(), 1, "{:?}", u.defined);
        assert_eq!(
            lines(&u),
            [("src/conclusions.rs".to_string(), vec![3, 4, 7])],
            "the return type, the literal and the generic argument"
        );
        let u = usages(&s, View::Base, "TreeSpec", Scope::All, 20)
            .await
            .unwrap();
        assert!(
            lines(&u).contains(&("src/methods.rs".to_string(), vec![2])),
            "the qualifier: {:?}",
            lines(&u)
        );
        let u = usages(&s, View::Base, "TreeSpec::main", Scope::All, 20)
            .await
            .unwrap();
        assert_eq!(
            u.defined
                .iter()
                .map(|d| (d.path.as_str(), d.line_start))
                .collect::<Vec<_>>(),
            [("src/wire.rs", 10)],
            "the method, not the free main"
        );
        assert_eq!(
            lines(&u),
            [("src/methods.rs".to_string(), vec![2])],
            "the call through the path, not main()"
        );
        // Task 25's review: an impl that names its type through a path (`impl crate::wire::TreeSpec`)
        let u = usages(&s, View::Base, "TreeSpec::build", Scope::All, 20)
            .await
            .unwrap();
        assert_eq!(
            u.defined
                .iter()
                .map(|d| (d.path.as_str(), d.line_start))
                .collect::<Vec<_>>(),
            [("src/more.rs", 2)]
        );
        for (name, line) in [("SETTINGS_ARE_THE_USERS", 3), ("on_evidence", 2)] {
            let u = usages(&s, View::Base, name, Scope::All, 20).await.unwrap();
            assert!(
                lines(&u).contains(&("src/evidence.rs".to_string(), vec![line])),
                "{name}: {:?}",
                lines(&u)
            );
        }
    })
}

#[test]
fn usages_are_grouped_by_their_definition_and_ranked() {
    saman::block_on_current(async {
        let (_d, s, _t) = store().await;
        let u = usages(&s, View::Base, "core_engine_start", Scope::All, 20)
            .await
            .unwrap();
        assert_eq!(u.defined.len(), 1);
        assert_eq!(u.defined[0].path, "src/core.rs");
        let got: Vec<(&str, u32, Option<&str>, u32)> = u
            .usages
            .iter()
            .map(|x| (x.path.as_str(), x.line, x.enclosing.as_deref(), x.n))
            .collect();
        // core.rs: only restart's use (the definition's own call is inside its span); the test file last
        assert!(
            got.contains(&("src/core.rs", 6, Some("restart"), 1)),
            "{got:?}"
        );
        assert!(
            got.contains(&("src/a.rs", 2, Some("a_handler"), 1)),
            "{got:?}"
        );
        assert!(
            got.contains(&("src/b.rs", 2, Some("b_handler"), 1)),
            "{got:?}"
        );
        assert_eq!(
            got.last().unwrap(),
            &("tests/core_test.rs", 2, Some("core_test"), 2),
            "{got:?}"
        );
        assert_eq!(got.len(), 4, "{got:?}");
        for w in u.usages.windows(2) {
            // tests after code, then by rank
            let test = |c: &str| u8::from(c == "test");
            assert!(
                (test(&w[0].class), -w[0].rank) <= (test(&w[1].class), -w[1].rank),
                "{got:?}"
            );
        }
        // scope tests: only the test file's use
        let u = usages(&s, View::Base, "core_engine_start", Scope::Tests, 20)
            .await
            .unwrap();
        assert_eq!(u.usages.len(), 1);
        let u = usages(&s, View::Base, "core_engine_start", Scope::All, 2)
            .await
            .unwrap();
        assert_eq!(u.usages.len(), 2, "k");
    })
}
