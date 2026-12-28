//! What the review of the store folders found: each case in which an update or a way back lost a store, left no hub, or
//! promised what it did not keep.
//!
//! test-pattern: sandbox (D): the parent's played host over real store files and a real record in a temp folder.

use super::in_use::{back_args, done, refused_with};
use super::*;
use runstav::install;

/// `work.db` at 3: two steps from 1.
static AT_3: Schema = schema("work.db", 1, &TO_3, Class::Source);

fn newer_work(fake: &Fake) -> PathBuf {
    paths::data_dir(&fake.env).join("stores/work.1/work.db")
}

fn lose_the_record(b: &saman::Blocking, fake: &Fake) {
    eitri::fs::remove_file(b, install::path(&paths::data_dir(&fake.env))).unwrap();
}

fn there(b: &saman::Blocking, path: &Path) -> bool {
    eitri::fs::present(b, path)
}

// 1: without the record nothing says which folder is in use
#[test]
fn a_lost_record_beside_a_numbered_folder_is_an_error_and_nothing_is_deleted() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, now) = installed_twice(b, d.path());
        lose_the_record(b, &fake);
        let said = Stores::of(b, &fake.env)
            .expect_err("no folder is taken without the record")
            .to_string();
        for word in ["install.json", "stores/work.1"] {
            assert!(said.contains(word), "{word}: {said}");
        }
        let (_, _, why) =
            refused_with(fake.update(b, &fake.from(&build(b, d.path(), "c3"))), &fake);
        assert!(why.contains("install.json"), "{why}");
        assert_eq!(look(b, &now), (Some(2), 1));
    })
    .unwrap();
}

// 1: a folder that the record does not list for deletion is reported and stays
#[test]
fn a_folder_that_the_record_does_not_list_is_reported_and_never_deleted() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, _) = installed_twice(b, d.path());
        let stray = paths::data_dir(&fake.env).join("stores/work.7");
        eitri::fs::create_dir_all(b, &stray).unwrap();
        eitri::fs::write(b, stray.join("work.db"), "someone's").unwrap();
        done(fake.update(b, &fake.from(&build(b, d.path(), "c3"))), &fake);
        assert!(there(b, &stray.join("work.db")), "{}", fake.said());
        assert!(fake.said().contains("stores/work.7"), "{}", fake.said());
    })
    .unwrap();
}

// 13: what an older program wrote at the first place after the store left it is not deleted
#[test]
fn a_first_place_with_newer_writes_is_kept_and_said() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, _) = installed_twice(b, d.path());
        urdr::open_fixture(&first_work(&fake.env))
            .unwrap()
            .execute_batch("insert into t values (8);")
            .unwrap();
        *fake.schemas.borrow_mut() = vec![&AT_3];
        done(fake.update(b, &fake.from(&build(b, d.path(), "c3"))), &fake);
        assert!(there(b, &first_work(&fake.env)), "{}", fake.said());
        assert!(fake.said().contains("written to"), "{}", fake.said());
    })
    .unwrap();
}

// 2: the hub that is started again opens its stores at once, so no lease may be held then
#[test]
fn the_old_hub_starts_again_after_a_failed_apply() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        done(fake.update(b, &fake.from(&build(b, d.path(), "c1"))), &fake);
        old_file(b, &fake.env);
        *fake.schemas.borrow_mut() = vec![&FAILS];
        fake.running.set(true);
        refused_with(fake.update(b, &fake.from(&build(b, d.path(), "c2"))), &fake);
        assert!(
            !fake.said().contains("did not start again"),
            "{}",
            fake.said()
        );
        assert!(fake.running.get());
    })
    .unwrap();
}

/// An install at c1 with a streams store that has one segment, updated to a version that changes its schema. The
/// segment of the older folder and of the newer one.
fn streams_moved(b: &saman::Blocking, d: &Path) -> (Fake, PathBuf, PathBuf) {
    let fake = Fake::new(d);
    done(fake.update(b, &fake.from(&build(b, d, "c1"))), &fake);
    let older = log_kept::streams_file(b, &fake.env, true);
    *fake.schemas.borrow_mut() = vec![log_kept::newer_streams()];
    done(fake.update(b, &fake.from(&build(b, d, "c2"))), &fake);
    let newer = Stores::of(b, &fake.env).unwrap().file(Kind::Streams);
    assert_ne!(newer, older);
    let segment = |file: &Path| {
        file.parent()
            .unwrap()
            .join("00000000000000ab/events.0000.seg")
    };
    (fake, segment(&older), segment(&newer))
}

fn streams_now(b: &saman::Blocking, fake: &Fake) -> PathBuf {
    Stores::of(b, &fake.env).unwrap().folder(Kind::Streams)
}

// 3: a newer log that lost events is not the history to keep, and the older one is never deleted by a way back
#[test]
fn a_back_over_a_newer_log_that_shrank_serves_the_older_one() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, older, newer) = streams_moved(b, d.path());
        eitri::fs::write(b, &newer, "the").unwrap();
        done(fake.update(b, &back_args()), &fake);
        assert!(there(b, &older), "{}", fake.said());
        assert_eq!(
            streams_now(b, &fake).join("00000000000000ab/events.0000.seg"),
            older
        );
    })
    .unwrap();
}

// 3: the older folder stays until the next checked update, also when the newer log is served
#[test]
fn a_back_that_keeps_the_newer_log_keeps_the_older_folder_too() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, older, newer) = streams_moved(b, d.path());
        eitri::fs::write(b, &newer, "the events and more").unwrap();
        done(fake.update(b, &back_args()), &fake);
        assert!(there(b, &older), "{}", fake.said());
        assert_eq!(
            streams_now(b, &fake).join("00000000000000ab/events.0000.seg"),
            newer
        );
    })
    .unwrap();
}

// 4: the folders that a way back left stay until an update passes its check, also over a roll back
#[test]
fn a_roll_back_keeps_what_an_earlier_way_back_left() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, now) = installed_twice(b, d.path());
        done(fake.update(b, &back_args()), &fake);
        *fake.says_commit.borrow_mut() = Some("other".into());
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c3")));
        assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
        *fake.says_commit.borrow_mut() = None;
        *fake.schemas.borrow_mut() = vec![&FAILS];
        refused_with(fake.update(b, &fake.from(&build(b, d.path(), "c4"))), &fake);
        assert!(there(b, &now), "{}", fake.said());
        assert_eq!(look(b, &now), (Some(2), 1));
    })
    .unwrap();
}

/// The allow-lists of [`jobs_installed_twice`]'s older store, as they were copied.
fn older_lists() -> Vec<(String, String, String)> {
    vec![
        row("p", "net", r#"["old.test:443"]"#),
        row("p", "tool", r#"["t1"]"#),
    ]
}

fn remove_store(b: &saman::Blocking, file: &Path) {
    for side in ["", "-wal", "-shm"] {
        let mut name = file.as_os_str().to_owned();
        name.push(side);
        let at = PathBuf::from(name);
        if eitri::fs::present(b, &at) {
            eitri::fs::remove_file(b, &at).unwrap();
        }
    }
}

// 5: with no jobs store of now neither its lists nor its counter are known
#[test]
fn a_back_over_a_missing_jobs_store_is_refused_and_changes_nothing() {
    saman::entry(|b| {
        for broken in ["gone", "counter"] {
            let d = tempfile::tempdir().unwrap();
            let (fake, older, newer) = jobs_installed_twice(b, d.path());
            if broken == "gone" {
                remove_store(b, &newer);
            } else {
                urdr::open_fixture(&newer)
                    .unwrap()
                    .execute("update meta set value = 'x7' where key = 'epoch'", [])
                    .unwrap();
            }
            let (_, _, why) = refused_with(fake.update(b, &back_args()), &fake);
            assert!(
                why.contains(&older.display().to_string()),
                "{broken}: {why}"
            );
            assert_eq!(fake.current_commit(b), "c2", "{broken}");
            assert_eq!(allow_rows(&older), older_lists(), "{broken}");
        }
    })
    .unwrap();
}

// 5: a roll back in the same run goes back, with the lists that it read when the update started
#[test]
fn a_roll_back_over_a_missing_jobs_store_uses_the_lists_of_the_start() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, older) = jobs_at_c1(b, d.path());
        put_allow_row(&older, "p", "tool", &["t1"]);
        let newer = paths::state_dir(&fake.env).join("hub/stores/jobs.1/jobs.db");
        let gone = newer.clone();
        *fake.on_check.borrow_mut() = Some(Box::new(move |b| remove_store(b, &gone)));
        *fake.says_commit.borrow_mut() = Some("other".into());
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c2")));
        assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
        assert_eq!(fake.current_commit(b), "c1");
        assert_eq!(allow_rows(&older), older_lists(), "{}", fake.said());
    })
    .unwrap();
}

// 6: the roll back after the links failed takes the lock that the update holds already
#[test]
fn the_hub_lock_is_taken_again_by_the_one_that_holds_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, _) = with_the_real_lock(b, d.path());
        let host = RealHost::new(&fake.env, false);
        host.hold_lock(b).unwrap();
        host.hold_lock(b).unwrap();
    })
    .unwrap();
}

// 7: a record that is written and not flushed names the copies, so they stay
#[test]
fn a_record_write_that_fails_after_its_rename_keeps_the_copies() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        done(fake.update(b, &fake.from(&build(b, d.path(), "c1"))), &fake);
        old_file(b, &fake.env);
        *fake.schemas.borrow_mut() = vec![&AT_2];
        fake.cut_at.set(Some(Cut::WriteUnflushed));
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c2")));
        assert!(!matches!(end, UpdateEnd::Done { .. }), "{end:?}");
        let state = install::read(b, &paths::data_dir(&fake.env))
            .unwrap()
            .unwrap();
        if state.current.folder(Kind::Work).unwrap().number == 1 {
            assert_eq!(look(b, &newer_work(&fake)), (Some(2), 1), "{}", fake.said());
        }
        assert!(there(b, &newer_work(&fake)) || fake.current_commit(b) == "c1");
        Stores::of(b, &fake.env)
            .unwrap()
            .to_open(b, Kind::Work)
            .expect("the record names a store that is there");
    })
    .unwrap();
}

/// The files named `work.db` under DIR.
fn work_files(b: &saman::Blocking, dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    for name in names(b, dir) {
        let at = dir.join(name);
        if at.file_name().is_some_and(|n| n == "work.db") {
            found.push(at);
        } else if eitri::fs::metadata(b, &at).is_ok_and(|m| m.is_dir()) {
            found.extend(work_files(b, &at));
        }
    }
    found
}

// 8: a store that the update makes again keeps its old rows, also after later updates
#[test]
fn a_store_that_is_made_again_keeps_its_old_file() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        done(fake.update(b, &fake.from(&build(b, d.path(), "c1"))), &fake);
        old_file(b, &fake.env);
        *fake.schemas.borrow_mut() = vec![&TOO_OLD];
        let args = Args {
            accept_loss: true,
            ..fake.from(&build(b, d.path(), "c2"))
        };
        done(fake.update(b, &args), &fake);
        done(fake.update(b, &fake.from(&build(b, d.path(), "c3"))), &fake);
        let kept = work_files(b, &paths::data_dir(&fake.env).join("backup/replaced"));
        assert_eq!(kept.len(), 1, "{}", fake.said());
        assert_eq!(look(b, &kept[0]).1, 1);
    })
    .unwrap();
}

// 10: a store that the new hub makes at its first start must be there from then on
#[test]
fn a_store_made_by_the_first_start_is_in_the_record() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let env = fake.env.clone();
        *fake.on_start.borrow_mut() = Some(Box::new(move |b| {
            old_file(b, &env);
        }));
        done(fake.update(b, &fake.from(&build(b, d.path(), "c1"))), &fake);
        let state = install::read(b, &paths::data_dir(&fake.env))
            .unwrap()
            .unwrap();
        assert!(state.current.folder(Kind::Work).unwrap().made);
    })
    .unwrap();
}

// 11: a record that cannot be read says what to do
#[test]
fn a_record_that_cannot_be_read_names_the_way_out() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, _) = installed_twice(b, d.path());
        eitri::replace_file(b, &install::path(&paths::data_dir(&fake.env)), b"{").unwrap();
        let said = Stores::of(b, &fake.env).unwrap_err().to_string();
        assert!(said.contains("backup"), "{said}");
    })
    .unwrap();
}
