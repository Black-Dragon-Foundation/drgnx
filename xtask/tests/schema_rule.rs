//! The `schema-*` rules of `cargo xtask standards` (design §4.7): one planted tree per rule, each shown rejected, and the
//! store map's Schema column read from the committed dumps. Each test runs the xtask binary on its own copy of the
//! fixture workspace and adds the files it needs.

use std::path::Path;

use stofn::proc::Command;

fn put(b: &saman::Blocking, path: impl AsRef<Path>, text: impl AsRef<[u8]>) {
    let path = path.as_ref();
    if let Some(dir) = path.parent() {
        eitri::fs::create_dir_all(b, dir).unwrap();
    }
    eitri::fs::write(b, path, text).unwrap();
}

fn copy(b: &saman::Blocking, from: &Path, to: &Path) {
    eitri::fs::create_dir_all(b, to).unwrap();
    for e in eitri::fs::read_dir(b, from).unwrap().flatten() {
        let (src, dst) = (e.path(), to.join(e.file_name()));
        if eitri::fs::is_dir(b, &src) {
            copy(b, &src, &dst);
        } else {
            eitri::fs::copy(b, &src, &dst).unwrap();
        }
    }
}

fn run(b: &saman::Blocking, dir: &Path, args: &[&str]) -> String {
    let out = Command::new(env!("CARGO_BIN_EXE_xtask"))
        .arg("standards")
        .arg("--root")
        .arg(dir)
        .args(args)
        .output(b)
        .unwrap();
    format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

/// A fresh copy of the fixture workspace, its generated files written.
fn fixture(b: &saman::Blocking) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    copy(
        b,
        &Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/ws"),
        dir.path(),
    );
    run(b, dir.path(), &["--write"]);
    dir
}

const OWNER: &str = "crates/hub/stately";

/// A source file with one `Schema` literal: DB's file kind, BASE and STEPS as the text of those fields.
fn chain(b: &saman::Blocking, ws: &Path, name: &str, db: &str, base: &str, steps: &str) -> String {
    let rel = format!("{OWNER}/src/{name}.rs");
    put(
        b,
        ws.join(&rel),
        format!(
            "//! A planted chain.\npub static CHAIN: urdr::Schema = urdr::Schema {{\n    file: \"{db}\",\n    base: {base},\n    steps: {steps},\n    create,\n}};\n"
        ),
    );
    rel
}

/// The dump `N.sql` of DB, its header naming number AT.
fn dump(b: &saman::Blocking, ws: &Path, db: &str, n: u32, at: u32) {
    put(
        b,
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
    saman::entry(|b| {
        let ws = fixture(b);
        let rel = chain(b, ws.path(), "orphan", "nowhere.db", "1", "&[]");
        dump(b, ws.path(), "nowhere.db", 1, 1);
        let out = run(b, ws.path(), &[]);
        assert_eq!(hits(&out, &rel, "schema-no-store-row").len(), 1, "{out}");
    })
    .unwrap();
}

#[test]
fn a_chain_whose_target_has_no_dump_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        // `runtime.db` has store rows in the fixture; the chain's target is 3 and only 2 is committed
        let rel = chain(
            b,
            ws.path(),
            "short",
            "runtime.db",
            "2",
            "&[Step { to: 3, up: Up::Sql(\"x\"), foreign_keys_off: false }]",
        );
        dump(b, ws.path(), "runtime.db", 2, 2);
        let out = run(b, ws.path(), &[]);
        assert_eq!(hits(&out, &rel, "schema-dump-missing").len(), 1, "{out}");
        assert!(
            hits(&out, &rel, "schema-no-store-row").is_empty(),
            "runtime.db has a store row: {out}"
        );
    })
    .unwrap();
}

#[test]
fn steps_that_skip_a_number_fail() {
    saman::entry(|b| {
    let ws = fixture(b);
    let rel = chain(
        b,
        ws.path(),
        "gap",
        "runtime.db",
        "1",
        "&[Step { to: 2, up: Up::Sql(\"a\"), foreign_keys_off: false }, Step { to: 4, up: Up::Sql(\"b\"), foreign_keys_off: false }]",
    );
    for n in 1..=4 {
        dump(b, ws.path(), "runtime.db", n, n);
    }
    let out = run(b, ws.path(), &[]);
    assert_eq!(hits(&out, &rel, "schema-step-gap").len(), 1, "{out}");
}).unwrap();
}

#[test]
fn a_dump_that_names_another_number_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        chain(b, ws.path(), "named", "runtime.db", "1", "&[]");
        // the file is `1.sql`, its header says 2: edited by hand, or moved
        dump(b, ws.path(), "runtime.db", 1, 2);
        let out = run(b, ws.path(), &[]);
        let rel = format!("{OWNER}/schema/runtime.db/1.sql");
        assert_eq!(hits(&out, &rel, "schema-dump-differs").len(), 1, "{out}");
    })
    .unwrap();
}

#[test]
fn a_step_outside_the_stores_migration_modules_fails() {
    saman::entry(|b| {
    let ws = fixture(b);
    let rel = format!("{OWNER}/src/elsewhere.rs");
    put(
        b,
        ws.path().join(&rel),
        "//! Not a migration module of any store.\nfn step() -> Step {\n    Step { to: 9, up: Up::Sql(\"x\"), foreign_keys_off: true }\n}\n",
    );
    let out = run(b, ws.path(), &[]);
    assert_eq!(
        hits(&out, &rel, "schema-step-outside-owner").len(),
        1,
        "{out}"
    );
}).unwrap();
}

#[test]
fn a_chain_with_steps_and_no_dump_of_its_base_fails() {
    saman::entry(|b| {
        let ws = fixture(b);
        // the steps start at 2 and the dump of the schema they start from (2) was never frozen
        let rel = chain(
            b,
            ws.path(),
            "unfrozen",
            "runtime.db",
            "2",
            "&[Step { to: 3, up: Up::Sql(\"x\"), foreign_keys_off: false }]",
        );
        dump(b, ws.path(), "runtime.db", 3, 3);
        let out = run(b, ws.path(), &[]);
        assert_eq!(
            hits(&out, &rel, "schema-create-changed-without-step").len(),
            1,
            "{out}"
        );
        assert!(hits(&out, &rel, "schema-dump-missing").is_empty(), "{out}");
    })
    .unwrap();
}

#[test]
fn store_map_schema_column_is_generated() {
    saman::entry(|b| {
        let ws = fixture(b);
        dump(b, ws.path(), "runtime.db", 7, 7);
        run(b, ws.path(), &["--write"]);
        let page =
            eitri::fs::read_to_string(b, ws.path().join("docs/develop/store-map.md")).unwrap();
        assert!(
            page.contains("| `jobs` | `owner` | source | `runtime.db` | 7 | `job` |"),
            "the column is the code's target, read from the dumps: {page}"
        );
    })
    .unwrap();
}
