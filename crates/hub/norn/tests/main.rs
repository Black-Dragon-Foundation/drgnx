//! The crate's integration tests, one binary (`cargo test -p norn --test it`; a file's rows are `<file>::<test>`).
//! Each `tests/<name>.rs` is a module below, so the lib links once, not once per file. A file that needs a
//! process of its own is a `[[test]]` of its own in Cargo.toml, with the reason there, and is named in `APART`.

mod parity;
// makes a deny list of its own, which only `test-hooks` gives: a build of norn alone (the timing lane) has none
#[cfg(feature = "test-hooks")]
mod parsed;
mod plugin_hooks;
mod schema;

/// The test files that are binaries of their own (Cargo.toml says why).
const APART: &[&str] = &[];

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

/// TEXT as the file at PATH, written through eitri (the files standard); the test's failure otherwise.
pub(crate) fn put_file(
    b: &saman::Blocking,
    path: impl AsRef<std::path::Path>,
    text: impl AsRef<[u8]>,
) {
    eitri::replace_file(b, path.as_ref(), text.as_ref()).unwrap();
}

/// The text of the file at PATH, read through eitri (a regular file, no link in the path); the test's failure
/// otherwise.
pub(crate) fn read_file(b: &saman::Blocking, path: impl AsRef<std::path::Path>) -> String {
    eitri::read_string(b, path.as_ref(), 16 << 20).unwrap()
}

/// The repository's `test/fixtures`, its checkout's own links resolved first (eitri refuses a link in any component).
pub(crate) fn fixtures(b: &saman::Blocking) -> std::path::PathBuf {
    eitri::fs::canonicalize(b, env!("CARGO_MANIFEST_DIR"))
        .unwrap()
        .join("../../../test/fixtures")
}

/// A `work.db` at FILE made whole (`test/fixtures/work-db.sql`), then SETUP run on it. A setup writes rows as schema 6
/// kept them (`insert into node ...`, `jtask`, `decision`, `edge`, `meta`): the views of those names take the inserts
/// through the triggers of `work-db-seed.sql`, dropped again before the hub opens the file.
pub(crate) fn seeded_work_db(b: &saman::Blocking, file: &std::path::Path, setup: &[&str]) {
    let conn = urdr::open_fixture(file).unwrap();
    conn.execute_batch(&read_file(b, fixtures(b).join("work-db.sql")))
        .unwrap();
    conn.execute_batch(&read_file(b, fixtures(b).join("work-db-seed.sql")))
        .unwrap();
    for sql in setup {
        conn.execute_batch(sql).unwrap();
    }
    conn.execute_batch(&read_file(b, fixtures(b).join("work-db-unseed.sql")))
        .unwrap();
}
