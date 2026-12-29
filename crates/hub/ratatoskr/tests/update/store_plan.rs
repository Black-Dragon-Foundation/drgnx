//! `store plan` and the store step of an update (`store apply`): what each would do, and what each did to the files.
//!
//! test-pattern: sandbox (D): real store files in a temp folder.

use super::*;

/// Every file under DIR with its bytes.
fn tree(b: &saman::Blocking, dir: &Path) -> Vec<(PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    if let Ok(entries) = eitri::fs::read_dir(b, dir) {
        for e in entries.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if eitri::fs::is_dir(b, e.path()) {
                out.extend(tree(b, &e.path()));
            } else if !name.ends_with("-wal") && !name.ends_with("-shm") {
                // a read-only open of a WAL file makes its side files; they are no store content
                out.push((e.path(), eitri::fs::read(b, e.path()).unwrap_or_default()));
            }
        }
    }
    out.sort();
    out
}

#[test]
fn plan_writes_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(d.path());
        old_file(b, &env);
        let before = (
            tree(b, &d.path().join("data")),
            tree(b, &d.path().join("state")),
        );
        let plan = plan::plan_with(b, &env, &[&AT_2], &|at| plan::free_bytes(b, at), 0).unwrap();
        assert_eq!(plan.rows.len(), 1);
        let after = (
            tree(b, &d.path().join("data")),
            tree(b, &d.path().join("state")),
        );
        assert_eq!(before, after, "not a file made, changed or deleted");
        // the registered stores too, in a folder that has none: still nothing made
        let empty = tempfile::tempdir().unwrap();
        plan::plan_all(b, &env_in(empty.path()), 0).unwrap();
        assert!(tree(b, empty.path()).is_empty());
    })
    .unwrap();
}

static E_NEW: Schema = schema("e.db", 1, &TO_3, Class::Source);
static E_OLD: Schema = schema("e.db", 1, &TO_2, Class::Source);
static MADE: Schema = schema("m.db", 1, &[], Class::Source);
static KEPT: Schema = schema("k.db", 1, &[], Class::Source);
static LOSES: Schema = schema("l.db", 2, &[], Class::Source);
static LOSES_OLD: Schema = schema("l.db", 1, &[], Class::Source);
static MIGRATES: Schema = schema("g.db", 1, &TO_2, Class::Source);
static MIGRATES_OLD: Schema = schema("g.db", 1, &[], Class::Source);

/// A file of SCHEMA's kind made at the schema OLD names.
fn made_at(b: &saman::Blocking, env: &Env, old: &Schema) {
    let path = plan::files_of(b, env, old).remove(0);
    eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
    let (conn, _) = urdr::schema::open(b, old, &path, &install_of(env)).unwrap();
    drop(conn);
}

#[test]
fn plan_shows_each_action() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(d.path());
        made_at(b, &env, &KEPT);
        made_at(b, &env, &MIGRATES_OLD);
        made_at(b, &env, &LOSES_OLD);
        made_at(b, &env, &E_NEW);
        let all = [&MADE, &KEPT, &MIGRATES, &LOSES, &E_OLD];
        let plan = plan::plan_with(b, &env, &all, &|at| plan::free_bytes(b, at), 0).unwrap();
        let act = |file: &str| plan.rows.iter().find(|r| r.file == file).unwrap().act;
        assert_eq!(act("m.db"), Act::Make);
        assert_eq!(act("k.db"), Act::Keep);
        assert_eq!(act("g.db"), Act::Migrate);
        assert_eq!(act("l.db"), Act::RebuildLosesData);
        assert_eq!(act("e.db"), Act::RefusedNewer);
        let text = plan::text(&plan);
        for word in [
            "make",
            "keep",
            "migrate 1 step",
            "rebuild (loses data)",
            "refused (newer)",
        ] {
            assert!(text.contains(word), "{word}: {text}");
        }
        assert_eq!(plan.warnings().count(), 2);
        assert!(text.contains("WARNING"), "{text}");
        // the source files that change are backed up first
        let backed: Vec<&str> = plan.backups().map(|r| r.file.as_str()).collect();
        assert!(
            backed.contains(&"g.db") && backed.contains(&"l.db"),
            "{backed:?}"
        );
        assert_eq!(plan::exit_code(&plan), 0);
    })
    .unwrap();
}

#[test]
fn plan_stops_when_the_backups_do_not_fit() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(d.path());
        old_file(b, &env);
        let nothing_free = |_: &Path| 0;
        let plan = plan::plan_with(b, &env, &[&AT_2], &nothing_free, 0).unwrap();
        assert!(plan.backup_bytes > 0);
        assert!(!plan.enough_space);
        assert_eq!(plan::exit_code(&plan), 5);
        assert!(plan::text(&plan).contains("NOT ENOUGH SPACE"));
        // the new version's own size counts too
        let roomy = |_: &Path| plan.backup_bytes * 3 + 10;
        let ok = plan::plan_with(b, &env, &[&AT_2], &roomy, 0).unwrap();
        assert_eq!(plan::exit_code(&ok), 0);
        let big = plan::plan_with(b, &env, &[&AT_2], &roomy, 100).unwrap();
        assert_eq!(plan::exit_code(&big), 5);
    })
    .unwrap();
}

/// A rebuild by `store apply` keeps the file that it replaces: the plan counts that room, and only that room.
#[test]
fn a_rebuild_needs_room_for_the_file_that_it_keeps() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(d.path());
        made_at(b, &env, &LOSES_OLD);
        let with = |free: u64| plan::plan_with(b, &env, &[&LOSES], &|_| free, 0).unwrap();
        let plan = with(u64::MAX);
        assert_eq!(plan.rows[0].act, Act::RebuildLosesData);
        let bytes = plan.rows[0].bytes;
        assert!(bytes > 0);
        assert_eq!(plan.backup_bytes, bytes);
        assert!(with(bytes).enough_space);
        assert_eq!(plan::exit_code(&with(bytes - 1)), 5);
    })
    .unwrap();
}

/// [D] pure (a file): the update's store step compacts a file it migrated (the hub is down), keeps its rows, and does
/// not compact a file it only keeps.
#[test]
fn store_apply_compacts_a_migrated_file_and_not_a_kept_one() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(d.path());
        let path = old_file(b, &env);
        let c = urdr::open_fixture(&path).unwrap();
        {
            let tx = c.unchecked_transaction().unwrap();
            for i in 0..3000 {
                tx.execute("insert into t values (?1)", [i]).unwrap();
            }
            tx.commit().unwrap();
        }
        // the bulk lives in a second table, then goes: free pages for the compaction to return
        c.execute_batch("create table junk(x text)").unwrap();
        let tx = c.unchecked_transaction().unwrap();
        for _ in 0..3000 {
            tx.execute("insert into junk values (?1)", ["y".repeat(2000)])
                .unwrap();
        }
        tx.commit().unwrap();
        c.execute_batch("drop table junk; pragma wal_checkpoint(TRUNCATE);")
            .unwrap();
        drop(c);
        let big = eitri::fs::metadata(b, &path).unwrap().len();
        // only keeping (the file is at the target): the size stays
        plan::apply_with(b, &env, &[&AT_1], "c1", false, None).unwrap();
        assert_eq!(eitri::fs::metadata(b, &path).unwrap().len(), big);
        // migrating: smaller afterwards, the rows are there
        let done = plan::apply_with(b, &env, &[&AT_2], "c1", false, None).unwrap();
        assert_eq!(done[0].outcome, "migrated");
        assert!(eitri::fs::metadata(b, &path).unwrap().len() < big / 2);
        assert_eq!(look(b, &path), (Some(2), 3001));
    })
    .unwrap();
}

/// With a state file, a kept store that is missing or empty ends the store step with its path, before a store is opened.
#[cfg(feature = "test-hooks")]
#[test]
fn store_apply_refuses_a_kept_store_that_is_not_there() {
    use runstav::stores::{Kind, Numbers, Stores, TEST_NUMBERS};
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mut env = env_in(d.path());
        let numbers = Numbers::WITHOUT_STATE_FILE
            .with(Kind::Decisions, 2)
            .with(Kind::Runtime, 3);
        env.vars
            .insert(TEST_NUMBERS.to_string(), numbers.to_string());
        let stores = Stores::of(b, &env).unwrap();
        let kept = [&vitni::decisions_db::SCHEMA, &vitni::runtime_db::SCHEMA];
        for schema in kept {
            made_at(b, &env, schema);
        }
        let apply = || plan::apply_with(b, &env, &kept, "c1", false, None);
        assert_eq!(apply().unwrap().len(), 2);
        let (first, second) = (stores.file(Kind::Decisions), stores.file(Kind::Runtime));
        let before = eitri::fs::read(b, &first).unwrap();
        for empty in [false, true] {
            eitri::fs::remove_file(b, &second).unwrap();
            if empty {
                eitri::fs::write(b, &second, "").unwrap();
            }
            let e = apply().unwrap_err();
            assert!(e.message().contains(&*second.to_string_lossy()), "{e}");
            assert_eq!(eitri::fs::present(b, &second), empty, "nothing is made");
            assert!(eitri::fs::read(b, &first).unwrap() == before);
            eitri::fs::write(b, &second, "").unwrap();
        }
        assert_eq!(eitri::fs::metadata(b, &second).unwrap().len(), 0);
        // with no state file, a store that is not there is not made here and is no error; no store has a numbered folder
        env.vars.remove(TEST_NUMBERS);
        let numbered = stores.folder(Kind::Decisions);
        eitri::fs::remove_dir_all(b, numbered.parent().unwrap()).unwrap();
        let applied = plan::apply_with(b, &env, &kept, "c1", false, None).unwrap();
        assert!(applied.is_empty(), "{applied:?}");
    })
    .unwrap();
}

// the backup sets of older programs go after a checked update: the plan counts them before
#[test]
fn the_plan_counts_the_backup_sets_of_older_programs() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let env = env_in(d.path());
        let set = paths::data_dir(&env).join("backup/pre-abc");
        eitri::fs::create_dir_all(b, set).unwrap();
        let found = plan::plan_all(b, &env, 0).unwrap();
        assert_eq!(found.old_backup_sets, 1);
        assert!(plan::text(&found).contains("1 backup sets of older programs"));
    })
    .unwrap();
}
