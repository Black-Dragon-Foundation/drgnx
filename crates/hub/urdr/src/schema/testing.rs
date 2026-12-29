//! What `schema_tests!` runs (design §4.8 points 1 and 2). Public so the owner crates' tests reach it; nothing else
//! calls it.

use super::{By, Install, Opened, Schema, check, open};
use crate::Connection;
use std::path::{Path, PathBuf};

/// F with the blocking token on the test's own thread, which no runtime owns (the owner crates need no `saman`).
pub fn with_token<T>(f: impl FnOnce(&saman::Blocking) -> T) -> T {
    saman::entry(f).expect("a test thread that no runtime owns")
}

fn dump_dir(manifest: &str, s: &Schema) -> PathBuf {
    Path::new(manifest).join("schema").join(s.slug())
}

fn install_in(dir: &Path) -> Install {
    Install {
        commit: "test",
        backup_root: dir.join("backup"),
        log: super::Log::default(),
        by: By::Update { accept_loss: false },
    }
}

/// The process of a test that seeds a store of an older schema opens it as `drgnx update` does: a start of the hub
/// changes the schema of no source or live store. Call it before the first open.
pub fn as_the_update() {
    super::set_install(Install {
        commit: "dev",
        backup_root: PathBuf::new(),
        log: super::Log::default(),
        by: By::Update { accept_loss: true },
    });
}

/// The dump at the target in `schema/<file>/<N>.sql` is what `create` makes (and is written when
/// `UPDATE_SCHEMA_DUMPS` is set).
pub fn dump_matches(b: &saman::Blocking, s: &Schema, manifest: &str) {
    let want = check::dump_of(s).expect("the dump of the schema");
    let file = dump_dir(manifest, s).join(format!("{}.sql", s.target()));
    if stig::var_os("UPDATE_SCHEMA_DUMPS").is_some() {
        if let Some(dir) = file.parent() {
            eitri::fs::create_dir_all(b, dir).expect("the dump folder");
        }
        eitri::replace_file(b, &file, want.as_bytes()).expect("the dump is written");
    }
    let have = eitri::read_string(b, &file, 4 << 20)
        .unwrap_or_else(|e| panic!("{}: no committed dump: {e}", file.display()));
    assert_eq!(
        have,
        want,
        "{}: the committed dump is not what `create` makes (UPDATE_SCHEMA_DUMPS=1 writes it); a changed `create` needs a step and a new dump",
        file.display()
    );
}

/// A file built from every committed dump (from `base` to the target) is migrated to a schema equal to a fresh one.
pub fn migrated_equals_fresh(b: &saman::Blocking, s: &Schema, manifest: &str, scratch: &Path) {
    let dir = dump_dir(manifest, s);
    let mut numbers: Vec<u32> = eitri::fs::read_dir(b, &dir)
        .unwrap_or_else(|e| panic!("{}: no dumps: {e}", dir.display()))
        .flatten()
        .filter_map(|e| {
            let name = e.file_name().to_string_lossy().into_owned();
            name.strip_suffix(".sql")?.parse().ok()
        })
        .filter(|n| (s.base..=s.target()).contains(n))
        .collect();
    numbers.sort_unstable();
    assert!(
        numbers.contains(&s.target()),
        "{}: no dump at the target {}",
        s.file,
        s.target()
    );
    if s.base < s.target() {
        assert!(
            numbers.contains(&s.base),
            "{}: no dump at the base {}",
            s.file,
            s.base
        );
    }
    let want = check::normalized(&check::fresh(s).expect("a fresh schema")).expect("normalized");
    for n in numbers {
        let tmp = scratch.join(n.to_string());
        eitri::fs::create_dir_all(b, &tmp).expect("a folder");
        let path = tmp.join(s.slug());
        let sql = eitri::read_string(b, &dir.join(format!("{n}.sql")), 4 << 20).expect("the dump");
        {
            let c = Connection::open(&path).expect("a file");
            // a dump from before every file kept its number in the `meta` table defines `meta` itself (work.db's view over
            // `kv`, up to 22): its number is in the table that view reads
            let own_meta = sql.to_ascii_lowercase().contains("view meta");
            if !own_meta {
                c.execute_batch(check::META_TABLE).expect("meta");
            }
            c.execute_batch(&sql).expect("the dump applies");
            c.execute(
                &format!(
                    "insert or replace into {}(key, value) values ('schema', ?1)",
                    if own_meta { "kv" } else { "meta" }
                ),
                [n.to_string()],
            )
            .expect("the number");
        }
        let (conn, opened) = open(b, s, &path, &install_in(&tmp)).expect("open");
        let conn = conn.unwrap_or_else(|| panic!("{} from {n}: {opened:?}", s.file));
        if n == s.target() {
            assert_eq!(opened, Opened::Current, "{} at {n}", s.file);
        } else {
            assert!(
                matches!(opened, Opened::Migrated { from, to, .. } if from == n && to == s.target()),
                "{} from {n}: {opened:?}",
                s.file
            );
        }
        assert_eq!(
            check::normalized(&conn).expect("normalized"),
            want,
            "{} migrated from {n} differs from a fresh file",
            s.file
        );
    }
}

/// A new file opens `Fresh`, and the next open is `Current` and writes nothing.
pub fn second_open_is_current(b: &saman::Blocking, s: &Schema, scratch: &Path) {
    let path = scratch.join(s.slug());
    let install = install_in(scratch);
    let (first, opened) = open(b, s, &path, &install).expect("open");
    assert_eq!(opened, Opened::Fresh, "{}", s.file);
    drop(first);
    let (second, opened) = open(b, s, &path, &install).expect("open again");
    assert_eq!(opened, Opened::Current, "{}", s.file);
    assert!(second.is_some());
}
