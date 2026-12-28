//! A real death of the updater process: at each step of an update and of a way back, inside a migration (of the update
//! and of `store apply`) and inside the clean-up. No destructor runs. The next command ends the work. Also a disk that
//! is full when the copy is made, and a hub folder that has moved stores for another data folder.
//!
//! test-pattern: sandbox (D): a child of the test binary dies; the parent reads the files that it left.

use super::in_use::{back_args, done, refused_with};
use super::*;

/// What the child does, `<scenario> <number>`, and the folder it does it in.
const DIE: &str = "DRGNX_TEST_DIE";
const DIE_IN: &str = "DRGNX_TEST_DIE_IN";
/// The child's test, as the test binary names it (the module path without the crate).
fn child_test() -> String {
    let module = module_path!()
        .split_once("::")
        .map_or(module_path!(), |(_, m)| m);
    format!("{module}::the_child_that_dies")
}

static TO_2_DIES: [SchemaStep; 1] = [SchemaStep {
    to: 2,
    up: Up::Rust(|_, _| std::process::abort()),
    foreign_keys_off: false,
}];
/// `work.db` at 2 whose step ends the process inside the migration's transaction.
static AT_2_DIES: Schema = schema("work.db", 1, &TO_2_DIES, Class::Source);
static AT_3_NOW: Schema = schema("work.db", 1, &TO_3, Class::Source);

const FORWARD: [Cut; 8] = [
    Cut::Leased,
    Cut::Copied(Kind::Work),
    Cut::Applied,
    Cut::Written,
    Cut::Linked,
    Cut::Started,
    Cut::Checked,
    Cut::Recorded,
];

const BACK: [Cut; 4] = [
    Cut::Prepared,
    Cut::BackWritten,
    Cut::BackLinked,
    Cut::BackStarted,
];

fn die_at(b: &saman::Blocking, fake: &Fake, cut: Cut, args: &Args) {
    fake.cut_at.set(Some(cut));
    fake.dies.set(true);
    let end = fake.update(b, args);
    panic!("the child did not die at {cut:?}: {end:?} {}", fake.said());
}

/// `c1` installed with a `work.db` at 1, and the schema of the next version.
fn ready(b: &saman::Blocking, d: &Path) -> Fake {
    let fake = Fake::new(d);
    done(fake.update(b, &fake.from(&build(b, d, "c1"))), &fake);
    old_file(b, &fake.env);
    *fake.schemas.borrow_mut() = vec![&AT_2];
    fake
}

#[test]
fn the_child_that_dies() {
    let (Some(what), Some(dir)) = (stig::var(DIE), stig::var_os(DIE_IN)) else {
        return;
    };
    let d = PathBuf::from(dir);
    let (scenario, n) = what.split_once(' ').expect("a scenario and a number");
    let n: usize = n.parse().unwrap();
    saman::entry(|b| match scenario {
        "forward" => {
            let fake = ready(b, &d);
            let args = fake.from(&build(b, &d, "c2"));
            die_at(b, &fake, FORWARD[n], &args);
        }
        "back" => {
            let (fake, _) = installed_twice(b, &d);
            die_at(b, &fake, BACK[n], &back_args());
        }
        "migration" => {
            let fake = ready(b, &d);
            *fake.schemas.borrow_mut() = vec![&AT_2_DIES];
            let end = fake.update(b, &fake.from(&build(b, &d, "c2")));
            panic!("the step did not run: {end:?} {}", fake.said());
        }
        "apply" => {
            let fake = Fake::new(&d);
            old_file(b, &fake.env);
            let end = plan::apply_with(b, &fake.env, &[&AT_2_DIES], "c2", false, None);
            panic!("the step did not run: {end:?}");
        }
        "clean" => {
            let (fake, _) = installed_twice(b, &d);
            *fake.schemas.borrow_mut() = vec![&AT_3_NOW];
            fake.die_on.set(Some("removed the old store"));
            let end = fake.update(b, &fake.from(&build(b, &d, "c3")));
            panic!("the clean-up removed nothing: {end:?} {}", fake.said());
        }
        // the folder `stores` of the data folder is a file system of 1 MiB, and the store is larger
        "full" => {
            let fake = ready(b, &d);
            let first = first_work(&fake.env);
            let (conn, _) = urdr::schema::open(b, &AT_1, &first, &install_of(&fake.env)).unwrap();
            conn.expect("the store opens")
                .execute_batch("insert into t values (zeroblob(4194304));")
                .unwrap();
            let (_, _, why) = refused_with(fake.update(b, &fake.from(&build(b, &d, "c2"))), &fake);
            assert!(why.contains("space") || why.contains("full"), "{why}");
            assert_eq!(fake.current_commit(b), "c1");
            assert_eq!(look(b, &first), (Some(1), 2));
            assert_eq!(work_now(b, &fake.env), first);
            let left = names(b, &paths::data_dir(&fake.env).join("stores"));
            assert!(left.is_empty(), "{left:?}");
        }
        other => panic!("no scenario {other}"),
    })
    .unwrap();
}

/// Run the child for WHAT in D through PROGRAM and its first arguments; its end and what it said.
fn child(
    b: &saman::Blocking,
    d: &Path,
    what: &str,
    mut argv: Vec<std::ffi::OsString>,
) -> (bool, String) {
    argv.push(std::env::current_exe().unwrap().into());
    argv.push(child_test().into());
    argv.extend(["--exact", "--nocapture"].map(Into::into));
    let out = holl::proc::Command::new(&argv[0])
        .args(&argv[1..])
        .env(DIE, what)
        .env(DIE_IN, d)
        .output(b)
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), said)
}

/// The child for WHAT dies in D.
fn dies(b: &saman::Blocking, d: &Path, what: &str) {
    let (ok, said) = child(b, d, what, Vec::new());
    assert!(!ok && !said.contains("panicked"), "{what}: {said}");
}

/// The install in D as the next process finds it.
fn after(d: &Path) -> Fake {
    let fake = Fake::new(d);
    *fake.schemas.borrow_mut() = vec![&AT_2];
    fake
}

#[test]
fn an_update_that_dies_at_each_step_is_ended_by_the_same_update() {
    saman::entry(|b| {
        for (n, cut) in FORWARD.into_iter().enumerate() {
            let d = tempfile::tempdir().unwrap();
            dies(b, d.path(), &format!("forward {n}"));
            let fake = after(d.path());
            assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1), "{cut:?}");
            done(fake.update(b, &fake.from(&build(b, d.path(), "c2"))), &fake);
            assert_eq!(fake.current_commit(b), "c2", "{cut:?}");
            assert_eq!(look(b, &work_now(b, &fake.env)), (Some(2), 1), "{cut:?}");
            done(fake.update(b, &back_args()), &fake);
            assert_eq!(fake.current_commit(b), "c1", "{cut:?}");
            assert_eq!(look(b, &work_now(b, &fake.env)), (Some(1), 1), "{cut:?}");
        }
    })
    .unwrap();
}

#[test]
fn a_back_that_dies_at_each_step_is_ended_by_the_next_command() {
    saman::entry(|b| {
        for (n, cut) in BACK.into_iter().enumerate() {
            let d = tempfile::tempdir().unwrap();
            dies(b, d.path(), &format!("back {n}"));
            let fake = after(d.path());
            // before the write of the record the way back is asked again; after it any update reads the record first
            let next = if cut == Cut::Prepared {
                back_args()
            } else {
                fake.from(&build(b, d.path(), "c1"))
            };
            let end = fake.update(b, &next);
            assert!(matches!(end, UpdateEnd::Done { .. }), "{cut:?}: {end:?}");
            assert_eq!(fake.current_commit(b), "c1", "{cut:?}");
            assert_eq!(work_now(b, &fake.env), first_work(&fake.env), "{cut:?}");
            assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1), "{cut:?}");
        }
    })
    .unwrap();
}

#[test]
fn a_death_inside_a_migration_of_the_update_leaves_the_old_store_and_no_new_version() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        dies(b, d.path(), "migration 0");
        let fake = after(d.path());
        assert_eq!(fake.current_commit(b), "c1");
        assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1));
        done(fake.update(b, &fake.from(&build(b, d.path(), "c2"))), &fake);
        assert_eq!(look(b, &work_now(b, &fake.env)), (Some(2), 1));
        assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1));
    })
    .unwrap();
}

#[test]
fn a_death_inside_a_migration_of_store_apply_leaves_the_store_as_it_was() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        dies(b, d.path(), "apply 0");
        let fake = after(d.path());
        assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1));
        plan::apply_with(b, &fake.env, &[&AT_2], "c2", false, None).unwrap();
        assert_eq!(look(b, &first_work(&fake.env)), (Some(2), 1));
    })
    .unwrap();
}

#[test]
fn a_death_inside_the_clean_up_keeps_each_store_that_a_version_uses() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        dies(b, d.path(), "clean 0");
        let fake = after(d.path());
        *fake.schemas.borrow_mut() = vec![&AT_3_NOW];
        assert_eq!(fake.current_commit(b), "c3");
        assert_eq!(look(b, &work_now(b, &fake.env)), (Some(3), 1));
        done(fake.update(b, &fake.from(&build(b, d.path(), "c3"))), &fake);
        assert_eq!(look(b, &work_now(b, &fake.env)), (Some(3), 1));
        done(fake.update(b, &back_args()), &fake);
        assert_eq!(fake.current_commit(b), "c2");
        assert_eq!(look(b, &work_now(b, &fake.env)), (Some(2), 1));
    })
    .unwrap();
}

#[test]
fn a_copy_on_a_full_disk_changes_nothing() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let stores = paths::data_dir(&env_in(d.path())).join("stores");
        eitri::fs::create_dir_all(b, &stores).unwrap();
        // a user namespace of the test's own, so that it may mount; the mount ends with the child
        let mut argv: Vec<std::ffi::OsString> = [
            "unshare",
            "-Urm",
            "sh",
            "-c",
            "mount -t tmpfs -o size=1m none \"$1\" && shift && exec \"$@\"",
            "sh",
        ]
        .map(Into::into)
        .to_vec();
        argv.push(stores.into());
        let (ok, said) = child(b, d.path(), "full 0", argv);
        assert!(ok, "{said}");
    })
    .unwrap();
}

// one state folder under two data folders: the second data folder has no record, and the hub folder has moved stores
#[test]
fn a_hub_folder_with_moved_stores_and_no_record_is_refused_and_kept() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let hub = Stores::of(b, &fake.env).unwrap().folder(Kind::Jobs);
        let moved = hub.join("stores/jobs.1");
        eitri::fs::create_dir_all(b, &moved).unwrap();
        eitri::fs::write(b, moved.join("jobs.db"), "the jobs of the other install").unwrap();
        let (_, _, why) =
            refused_with(fake.update(b, &fake.from(&build(b, d.path(), "c1"))), &fake);
        assert!(
            why.contains("install.json") && why.contains("jobs.1"),
            "{why}"
        );
        assert!(eitri::fs::present(b, moved.join("jobs.db")));
    })
    .unwrap();
}
