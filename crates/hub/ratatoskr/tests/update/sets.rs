//! More than one try: a failed update, and a way back, leave the stores of the current version with all that was written
//! to them, whatever an earlier try has left in other folders.
//!
//! test-pattern: sandbox (D): the parent's played host over real store files in a temp folder.

use super::in_use::{back_args, done, refused_with};
use super::*;

/// A second source store beside `work.db`, at 1 and one step forward.
static DECISIONS_1: Schema = Schema {
    place: Place::One(Root::State, "hub/decisions.db"),
    ..schema("decisions.db", 1, &[], Class::Source)
};
static DECISIONS_2: Schema = Schema {
    place: Place::One(Root::State, "hub/decisions.db"),
    ..schema("decisions.db", 1, &TO_2, Class::Source)
};
/// A store whose one step cannot run.
static JOBS_AT_1: Schema = Schema {
    place: Place::One(Root::State, "hub/jobs.db"),
    ..schema("jobs.db", 1, &[], Class::Source)
};
static JOBS_FAIL: Schema = Schema {
    place: Place::One(Root::State, "hub/jobs.db"),
    ..schema("jobs.db", 1, &BAD_STEP, Class::Source)
};

/// The store of the kind S made at its number.
fn made(b: &saman::Blocking, fake: &Fake, s: &'static Schema) {
    let path = plan::files_of(b, &fake.env, s).remove(0);
    eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
    let (conn, opened) = urdr::schema::open(b, s, &path, &install_of(&fake.env)).unwrap();
    assert!(conn.is_some(), "{opened:?}");
}

/// The files of the two stores that the version now current uses.
fn now(b: &saman::Blocking, fake: &Fake) -> Vec<PathBuf> {
    let stores = Stores::of(b, &fake.env).unwrap();
    vec![stores.file(Kind::Work), stores.file(Kind::Decisions)]
}

/// One more row in each store of the current version: what a day of work writes.
fn a_day(files: &[PathBuf]) {
    for file in files {
        urdr::open_fixture(file)
            .unwrap()
            .execute_batch("insert into t (a) values (8);")
            .unwrap();
    }
}

/// `c1` installed, two source stores with a row each, and a first try of `c2` that failed its check.
fn tried_once(b: &saman::Blocking, d: &Path) -> Fake {
    let fake = Fake::new(d);
    done(fake.update(b, &fake.from(&build(b, d, "c1"))), &fake);
    for schema in [&AT_1, &DECISIONS_1, &JOBS_AT_1] {
        made(b, &fake, schema);
    }
    a_day(&now(b, &fake));
    *fake.schemas.borrow_mut() = vec![&AT_2, &DECISIONS_2];
    *fake.says_commit.borrow_mut() = Some("other".into());
    let end = fake.update(b, &fake.from(&build(b, d, "c2")));
    assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
    *fake.says_commit.borrow_mut() = None;
    all_are(b, &fake, (Some(1), 1));
    fake
}

fn all_are(b: &saman::Blocking, fake: &Fake, want: (Option<u32>, i64)) {
    for file in now(b, fake) {
        assert_eq!(look(b, &file), want, "{}", file.display());
    }
}

#[test]
fn a_second_try_that_fails_keeps_what_was_written_since_the_first() {
    saman::entry(|b| {
        for in_the_apply in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let fake = tried_once(b, d.path());
            a_day(&now(b, &fake));
            if in_the_apply {
                fake.schemas.borrow_mut().push(&JOBS_FAIL);
            } else {
                *fake.says_commit.borrow_mut() = Some("other".into());
            }
            let end = fake.update(b, &fake.from(&build(b, d.path(), "c2")));
            assert_eq!(
                matches!(end, UpdateEnd::RolledBack { .. }),
                !in_the_apply,
                "{end:?}"
            );
            all_are(b, &fake, (Some(1), 2));
            assert_eq!(fake.current_commit(b), "c1");
        }
    })
    .unwrap();
}

#[test]
fn a_back_after_a_second_try_gives_the_state_directly_before_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = tried_once(b, d.path());
        a_day(&now(b, &fake));
        done(fake.update(b, &fake.from(&build(b, d.path(), "c2"))), &fake);
        all_are(b, &fake, (Some(2), 2));
        a_day(&now(b, &fake));
        done(fake.update(b, &back_args()), &fake);
        assert_eq!(fake.current_commit(b), "c1");
        all_are(b, &fake, (Some(1), 2));
    })
    .unwrap();
}

#[test]
fn a_second_back_changes_no_store_and_names_the_way_forward() {
    saman::entry(|b| {
        for rolled_back in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let fake = tried_once(b, d.path());
            if !rolled_back {
                done(fake.update(b, &fake.from(&build(b, d.path(), "c2"))), &fake);
                done(fake.update(b, &back_args()), &fake);
            }
            a_day(&now(b, &fake));
            let (at, code, why) = refused_with(fake.update(b, &back_args()), &fake);
            assert_eq!((at, code), (Step::Choose, 2), "{why}");
            all_are(b, &fake, (Some(1), 2));
            assert_eq!(fake.current_commit(b), "c1");
            // the command that it names installs that version, with a copy of the stores of now
            let newer = fake.layout.version(&version_id("c2", "b-c2"));
            let command = format!("`drgnx update --from {}`", newer.display());
            assert!(why.contains(&command), "{why}");
            done(fake.update(b, &fake.from(&newer)), &fake);
            all_are(b, &fake, (Some(2), 2));
            done(fake.update(b, &back_args()), &fake);
            all_are(b, &fake, (Some(1), 2));
        }
    })
    .unwrap();
}

// a roll back is a way back too: after it there is no older version to go to, and no older folder comes back
#[test]
fn a_back_after_a_roll_back_brings_no_older_folder() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, file) = installed_twice(b, d.path());
        *fake.says_commit.borrow_mut() = Some("other".into());
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c3")));
        assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
        *fake.says_commit.borrow_mut() = None;
        a_day(std::slice::from_ref(&file));
        let (at, code, why) = refused_with(fake.update(b, &back_args()), &fake);
        assert_eq!((at, code), (Step::Choose, 2), "{why}");
        assert!(why.contains("came back from"), "{why}");
        assert_eq!(fake.current_commit(b), "c2");
        assert_eq!(look(b, &file), (Some(2), 2), "{}", fake.said());
    })
    .unwrap();
}
