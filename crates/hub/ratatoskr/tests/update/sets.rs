//! The backup sets: a failed update, and a way back, give the stores the state directly before the update, whatever an
//! earlier update to the same commit has left.
//!
//! test-pattern: sandbox (D): the parent's played host over real store files in a temp folder.

use super::in_use::{back_args, done, refused_with};
use super::*;

/// `work.db` in the data folder at 1, and one step forward.
static WORK_1: Schema = Schema {
    place: Place::One(Root::Data, "work.db"),
    ..schema("work.db", 1, &[], Class::Source)
};
static WORK_2: Schema = Schema {
    place: Place::One(Root::Data, "work.db"),
    ..schema("work.db", 1, &TO_2, Class::Source)
};
/// A store whose one step cannot run.
static LAST_1: Schema = schema("z.db", 1, &[], Class::Source);
static LAST_FAILS: Schema = schema("z.db", 1, &BAD_STEP, Class::Source);

/// The store of the kind S made at its number; its path.
fn made(b: &saman::Blocking, fake: &Fake, s: &'static Schema) -> PathBuf {
    let path = plan::files_of(b, &fake.env, s).remove(0);
    eitri::fs::create_dir_all(b, path.parent().unwrap()).unwrap();
    let (conn, opened) = urdr::schema::open(b, s, &path, &install_of(&fake.env)).unwrap();
    assert!(conn.is_some(), "{opened:?}");
    path
}

/// One more row in each of FILES: what a day of work writes.
fn a_day(files: &[PathBuf]) {
    for file in files {
        urdr::open_fixture(file)
            .unwrap()
            .execute_batch("insert into t (a) values (8);")
            .unwrap();
    }
}

/// `c1` installed, two source stores with a row each, and a first try of `c2` that failed its check.
fn tried_once(b: &saman::Blocking, d: &Path) -> (Fake, Vec<PathBuf>) {
    let fake = Fake::new(d);
    done(fake.update(b, &fake.from(&build(b, d, "c1"))), &fake);
    let files = vec![made(b, &fake, &WORK_1), made(b, &fake, &AT_1)];
    made(b, &fake, &LAST_1);
    a_day(&files);
    *fake.schemas.borrow_mut() = vec![&WORK_2, &AT_2];
    *fake.says_commit.borrow_mut() = Some("other".into());
    let end = fake.update(b, &fake.from(&build(b, d, "c2")));
    assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
    *fake.says_commit.borrow_mut() = None;
    all_are(b, &files, (Some(1), 1));
    (fake, files)
}

fn all_are(b: &saman::Blocking, files: &[PathBuf], want: (Option<u32>, i64)) {
    for file in files {
        assert_eq!(look(b, file), want, "{}", file.display());
    }
}

/// The names of the sets of `c2`.
fn sets_of_c2(b: &saman::Blocking, fake: &Fake) -> Vec<String> {
    let mut all = names(b, &fake.layout.backup_root());
    all.retain(|n| n.starts_with("pre-c2"));
    all
}

#[test]
fn a_second_try_that_fails_keeps_what_was_written_since_the_first() {
    saman::entry(|b| {
        for in_the_apply in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let (fake, files) = tried_once(b, d.path());
            a_day(&files);
            if in_the_apply {
                fake.schemas.borrow_mut().push(&LAST_FAILS);
            } else {
                *fake.says_commit.borrow_mut() = Some("other".into());
            }
            let end = fake.update(b, &fake.from(&build(b, d.path(), "c2")));
            assert_eq!(
                matches!(end, UpdateEnd::RolledBack { .. }),
                !in_the_apply,
                "{end:?}"
            );
            all_are(b, &files, (Some(1), 2));
            assert_eq!(fake.current_commit(b), "c1");
            // the copies of both tries are there until an update works
            assert_eq!(sets_of_c2(b, &fake).len(), 2, "{:?}", sets_of_c2(b, &fake));
        }
    })
    .unwrap();
}

#[test]
fn a_back_after_a_second_try_gives_the_state_directly_before_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, files) = tried_once(b, d.path());
        a_day(&files);
        done(fake.update(b, &fake.from(&build(b, d.path(), "c2"))), &fake);
        all_are(b, &files, (Some(2), 2));
        a_day(&files);
        done(fake.update(b, &back_args()), &fake);
        assert_eq!(fake.current_commit(b), "c1");
        all_are(b, &files, (Some(1), 2));
    })
    .unwrap();
}

#[test]
fn a_second_back_puts_no_store_back_and_names_the_way_forward() {
    saman::entry(|b| {
        for rolled_back in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let (fake, files) = tried_once(b, d.path());
            if !rolled_back {
                done(fake.update(b, &fake.from(&build(b, d.path(), "c2"))), &fake);
                done(fake.update(b, &back_args()), &fake);
            }
            a_day(&files);
            let (at, code, why) = refused_with(fake.update(b, &back_args()), &fake);
            assert_eq!((at, code), (Step::Choose, 2), "{why}");
            all_are(b, &files, (Some(1), 2));
            assert_eq!(fake.current_commit(b), "c1");
            // the command that it names installs that version, with a copy of the stores of now
            let newer = fake.layout.version(&version_id("c2", "b-c2"));
            let command = format!("`drgnx update --from {}`", newer.display());
            assert!(why.contains(&command), "{why}");
            done(fake.update(b, &fake.from(&newer)), &fake);
            all_are(b, &files, (Some(2), 2));
            done(fake.update(b, &back_args()), &fake);
            all_are(b, &files, (Some(1), 2));
        }
    })
    .unwrap();
}

// the version that is current has a set of its own update; a later one changed no store and was rolled back. `--back` then
// put the set of the current version over the stores
#[test]
fn a_back_after_a_roll_back_does_not_use_the_set_of_the_version_that_is_current() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, file) = installed_twice(b, d.path());
        *fake.says_commit.borrow_mut() = Some("other".into());
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c3")));
        assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
        *fake.says_commit.borrow_mut() = None;
        a_day(std::slice::from_ref(&file));
        done(fake.update(b, &back_args()), &fake);
        assert_eq!(fake.current_commit(b), "c3");
        assert_eq!(look(b, &file), (Some(2), 2), "{}", fake.said());
    })
    .unwrap();
}
