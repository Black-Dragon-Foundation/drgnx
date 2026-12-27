//! The crate's integration tests, one binary (`cargo nextest run -p muninn --test it`; a file's rows are
//! `<file>::<test>`). Run it with nextest only: the `search_*` files move the process-wide virtual clock, so each test
//! needs a process of its own (docs/develop/testing.md).

mod search_cache;
mod search_engine;
mod search_engine_pick;
mod search_extra_gpus;
mod search_fresh;
mod search_history;
mod search_manage;
mod search_packs;
mod search_record;
mod search_rerank;
mod search_send;
mod search_states;
mod search_tei_support;
mod search_work;

/// `autotests = false` means a file nobody lists never runs, and nothing says so: a new `tests/*.rs` must be a `mod`
/// line above.
#[test]
fn every_test_file_is_a_module_here() {
    saman::entry(|b| {
        let main = include_str!("main.rs");
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let mut unlisted = Vec::new();
        for entry in eitri::fs::read_dir(b, dir).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_none_or(|e| e != "rs") {
                continue;
            }
            let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
            if name != "main" && !main.lines().any(|l| l.trim() == format!("mod {name};")) {
                unlisted.push(format!("tests/{name}.rs"));
            }
        }
        unlisted.sort();
        assert!(
            unlisted.is_empty(),
            "no `mod` line in tests/main.rs: {unlisted:?}"
        );
    })
    .unwrap();
}
