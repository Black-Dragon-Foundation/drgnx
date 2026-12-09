//! The crate's integration tests, one binary (`cargo test -p hrafn --test it`; a file's rows are `<file>::<test>`).
//! Each `tests/<name>.rs` is a module below, so the lib links once, not once per file. A file that needs a
//! process of its own is a `[[test]]` of its own in Cargo.toml, with the reason there, and is named in `APART`.

mod cache;
mod chunk_cpp;
mod chunk_csharp;
mod chunk_elisp;
mod chunk_golden;
mod chunk_langs;
mod chunk_other;
mod door;
mod eval;
mod exact;
mod files;
mod gitfx;
mod graph;
mod hand_set;
mod history_set;
mod index;
mod map;
mod merges;
mod ngram;
mod notebook;
mod overlay;
mod parse_key;
mod plan;
mod pool;
mod query;
mod rank;
mod refs;
mod rerank;
mod rules;
mod saves;
mod scan;
mod schema;
mod shared_content;
mod snapshot;
mod speed;
mod state;
mod store;
mod store_end;
mod structural;
mod symbol_at;
mod symbols;
mod tokens;
mod usage_golden;
mod vector_pack;
mod view_query;

/// A new parser set of the grammars of the tests' lock (`DRGNX_PACK_LOCK`, `DRGNX_PACK_GRAMMARS`: the libraries
/// `test/packs/hub-grammars.sh` built).
pub(crate) fn new_set() -> hrafn::chunk::ParserSet {
    let lock = std::env::var_os("DRGNX_PACK_LOCK").expect("DRGNX_PACK_LOCK");
    let grammars = std::env::var_os("DRGNX_PACK_GRAMMARS").expect("DRGNX_PACK_GRAMMARS");
    hrafn::chunk::ParserSet::of_grammars(
        skald::registry::Grammars::load_lock(
            std::path::Path::new(&lock),
            std::path::Path::new(&grammars),
        )
        .expect("the tests' grammars"),
    )
}

/// The set the tests that only read it parse with, loaded once for the binary (a test that changes or compares sets
/// makes its own with [`new_set`]).
pub(crate) fn set() -> &'static hrafn::chunk::ParserSet {
    static SET: std::sync::OnceLock<hrafn::chunk::ParserSet> = std::sync::OnceLock::new();
    SET.get_or_init(new_set)
}

/// The store at PATH, chunking with a new set of the tests' grammars (the store's own holder).
pub(crate) fn open_store(
    b: &saman::Blocking,
    path: &std::path::Path,
) -> Result<hrafn::CodeStore, hrafn::StoreError> {
    hrafn::CodeStore::open_with(
        b,
        path,
        std::sync::Arc::new(hrafn::chunk::Parsers::new(new_set())),
    )
}

/// F, a blocking step of an async test (a store's open, a scan), on the blocking `SQLITE` class: never on the test's
/// runtime thread.
pub(crate) async fn on_class<T: Send + 'static>(
    f: impl FnOnce(&saman::Blocking) -> T + Send + 'static,
) -> T {
    saman::blocking::SQLITE
        .run("hrafn-test", f)
        .await
        .expect("the SQLITE class runs the step")
}

/// [`open_store`] for an async test, on [`on_class`].
pub(crate) async fn open_store_on(
    path: impl Into<std::path::PathBuf>,
) -> Result<hrafn::CodeStore, hrafn::StoreError> {
    let path = path.into();
    on_class(move |b| open_store(b, &path)).await
}

/// The test files that are binaries of their own (Cargo.toml says why).
const APART: &[&str] = &["chunk_missing", "door_no_git", "fetched_pack", "lang_stamp"];

/// `autotests = false` means a file nobody lists never runs, and nothing says so: a new `tests/*.rs` must be a `mod`
/// line above, or (process of its own) a `[[test]]` in Cargo.toml and a name in `APART`.
#[test]
fn every_test_file_is_a_module_here_or_a_declared_binary() {
    let main = include_str!("main.rs");
    let manifest = include_str!("../Cargo.toml");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    let mut unlisted = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        if name == "main" {
            continue;
        }
        let listed = if APART.contains(&name.as_str()) {
            manifest.contains(&format!("name = \"{name}\""))
        } else {
            main.lines().any(|l| l.trim() == format!("mod {name};"))
        };
        if !listed {
            unlisted.push(format!("tests/{name}.rs"));
        }
    }
    unlisted.sort();
    assert!(
        unlisted.is_empty(),
        "no `mod` line in tests/main.rs (or no [[test]] for an APART file): {unlisted:?}"
    );
}
