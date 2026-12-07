//! The `schema-*` rules of `cargo xtask standards` (design §4.7): one planted tree per rule, each shown rejected, and the
//! store map's Schema column read from the committed dumps. Each test runs the xtask binary on its own copy of the
//! fixture workspace and adds the files it needs.

use std::path::Path;

use stofn::proc::Command;

fn put(path: impl AsRef<Path>, text: impl AsRef<[u8]>) {
    let path = path.as_ref();
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).unwrap();
    }
    eitri::fs::write(path, text).unwrap();
}

fn copy(from: &Path, to: &Path) {
    std::fs::create_dir_all(to).unwrap();
    for e in std::fs::read_dir(from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if src.is_dir() {
            copy(&src, &dst);
        } else {
            std::fs::copy(&src, &dst).unwrap();
        }
    }
}

fn run(dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("standards")
        .arg("--root")
        .arg(dir)
        .args(args)
        .output()
        .unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A fresh copy of the fixture workspace, its generated files written.
fn fixture() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy(
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ws"),
        dir.path(),
    );
    run(dir.path(), &["--write"]);
    dir
}

const OWNER: &str = "crates/hub/stately";

/// A source file with one `Schema` literal: DB's file kind, BASE and STEPS as the text of those fields.
fn chain(ws: &Path, name: &str, db: &str, base: &str, steps: &str) -> String {
    let rel = format!("{OWNER}/src/{name}.rs");
    put(
        ws.join(&rel),
        format!(
            "//! A planted chain.\npub static CHAIN: urdr::Schema = urdr::Schema {{\n    file: \"{db}\",\n    base: {base},\n    steps: {steps},\n    create,\n}};\n"
        ),
    );
    rel
}

/// The dump `N.sql` of DB, its header naming number AT.
fn dump(ws: &Path, db: &str, n: u32, at: u32) {
    put(
        ws.join(OWNER)
            .join("schema")
            .join(db)
            .join(format!("{n}.sql")),
        format!(
            "-- drgnx schema dump: {db} at {at} (cargo test with UPDATE_SCHEMA_DUMPS=1 writes it)\ncreate table t(x);\n"
        ),
    );
}

/// The findings of RULE at FILE.
fn hits<'a>(out: &'a str, file: &str, rule: &str) -> Vec<&'a str> {
    out.lines()
        .filter(|l| {
            l.starts_with(&format!("{file}:")) && l.contains(&format!("[standards/{rule}]"))
        })
        .collect()
}

#[test]
fn a_chain_with_no_store_row_fails() {
    let ws = fixture();
    let rel = chain(ws.path(), "orphan", "nowhere.db", "1", "&[]");
    dump(ws.path(), "nowhere.db", 1, 1);
    let out = run(ws.path(), &[]);
    assert_eq!(hits(&out, &rel, "schema-no-store-row").len(), 1, "{out}");
}

#[test]
fn a_chain_whose_target_has_no_dump_fails() {
    let ws = fixture();
    // `runtime.db` has store rows in the fixture; the chain's target is 3 and only 2 is committed
    let rel = chain(
        ws.path(),
        "short",
        "runtime.db",
        "2",
        "&[Step { to: 3, up: Up::Sql(\"x\"), foreign_keys_off: false }]",
    );
    dump(ws.path(), "runtime.db", 2, 2);
    let out = run(ws.path(), &[]);
    assert_eq!(hits(&out, &rel, "schema-dump-missing").len(), 1, "{out}");
    assert!(
        hits(&out, &rel, "schema-no-store-row").is_empty(),
        "runtime.db has a store row: {out}"
    );
}

#[test]
fn steps_that_skip_a_number_fail() {
    let ws = fixture();
    let rel = chain(
        ws.path(),
        "gap",
        "runtime.db",
        "1",
        "&[Step { to: 2, up: Up::Sql(\"a\"), foreign_keys_off: false }, Step { to: 4, up: Up::Sql(\"b\"), foreign_keys_off: false }]",
    );
    for n in 1..=4 {
        dump(ws.path(), "runtime.db", n, n);
    }
    let out = run(ws.path(), &[]);
    assert_eq!(hits(&out, &rel, "schema-step-gap").len(), 1, "{out}");
}

#[test]
fn a_dump_that_names_another_number_fails() {
    let ws = fixture();
    chain(ws.path(), "named", "runtime.db", "1", "&[]");
    // the file is `1.sql`, its header says 2: edited by hand, or moved
    dump(ws.path(), "runtime.db", 1, 2);
    let out = run(ws.path(), &[]);
    let rel = format!("{OWNER}/schema/runtime.db/1.sql");
    assert_eq!(hits(&out, &rel, "schema-dump-differs").len(), 1, "{out}");
}

#[test]
fn a_step_outside_the_stores_migration_modules_fails() {
    let ws = fixture();
    let rel = format!("{OWNER}/src/elsewhere.rs");
    put(
        ws.path().join(&rel),
        "//! Not a migration module of any store.\nfn step() -> Step {\n    Step { to: 9, up: Up::Sql(\"x\"), foreign_keys_off: true }\n}\n",
    );
    let out = run(ws.path(), &[]);
    assert_eq!(
        hits(&out, &rel, "schema-step-outside-owner").len(),
        1,
        "{out}"
    );
}

#[test]
fn a_chain_with_steps_and_no_dump_of_its_base_fails() {
    let ws = fixture();
    // the steps start at 2 and the dump of the schema they start from (2) was never frozen
    let rel = chain(
        ws.path(),
        "unfrozen",
        "runtime.db",
        "2",
        "&[Step { to: 3, up: Up::Sql(\"x\"), foreign_keys_off: false }]",
    );
    dump(ws.path(), "runtime.db", 3, 3);
    let out = run(ws.path(), &[]);
    assert_eq!(
        hits(&out, &rel, "schema-create-changed-without-step").len(),
        1,
        "{out}"
    );
    assert!(hits(&out, &rel, "schema-dump-missing").is_empty(), "{out}");
}

#[test]
fn store_map_schema_column_is_generated() {
    let ws = fixture();
    dump(ws.path(), "runtime.db", 7, 7);
    run(ws.path(), &["--write"]);
    let page = eitri::fs::read_to_string(ws.path().join("docs/develop/store-map.md")).unwrap();
    assert!(
        page.contains("| `jobs` | `owner` | source | `runtime.db` | 7 | `job` |"),
        "the column is the code's target, read from the dumps: {page}"
    );
}
