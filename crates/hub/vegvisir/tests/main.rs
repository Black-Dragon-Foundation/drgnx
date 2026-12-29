//! The crate's integration tests, one binary (`cargo test -p vegvisir --test it`; a file's rows are `<file>::<test>`).
//! Each `tests/<name>.rs` is a module below, so the lib links once, not once per file. A file that needs a
//! process of its own is a `[[test]]` of its own in Cargo.toml, with the reason there, and is named in `APART`.

mod budget;
mod layout;
mod list;
mod list_budget;
mod nav;
mod orders;
mod render;
mod schedule;
mod show;
mod target;
mod tasks;
mod trail;
mod wire;

/// The test files that are binaries of their own (Cargo.toml says why).
const APART: &[&str] = &["timing"];

/// `autotests = false` means a file nobody lists never runs, and nothing says so: a new `tests/*.rs` must be a `mod`
/// line above, or (process of its own) a `[[test]]` in Cargo.toml and a name in `APART`.
#[test]
fn every_test_file_is_a_module_here_or_a_declared_binary() {
    saman::entry(|b| {
        let main = include_str!("main.rs");
        let manifest = include_str!("../Cargo.toml");
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
        let mut unlisted = Vec::new();
        for entry in eitri::fs::read_dir(b, dir).unwrap() {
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
    })
    .unwrap();
}
