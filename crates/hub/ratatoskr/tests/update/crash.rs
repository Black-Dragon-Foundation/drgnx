//! A stop between each two steps of an update and of a way back, and what the next command does from there; an install
//! with no record of the store folders; and what a program that is not the current one does.
//!
//! test-pattern: sandbox (D): the parent's played host over real store files and a real record in a temp folder; the last
//! two tests run the real binary in folders of their own.

use super::in_use::{back_args, done, refused_with};
use super::*;
use crate::support::{BIN, Root as HubRoot};
use runstav::install::{self, Folder, State, Version};

/// `work.db` at 3: two steps from 1.
static AT_3: Schema = schema("work.db", 1, &TO_3, Class::Source);

fn record(b: &saman::Blocking, fake: &Fake) -> State {
    install::read(b, &paths::data_dir(&fake.env))
        .unwrap()
        .expect("the install has its record")
}

/// The numbered folders of the data folder of FAKE.
fn folders(b: &saman::Blocking, fake: &Fake) -> Vec<String> {
    names(b, &paths::data_dir(&fake.env).join("stores"))
}

/// `c1` installed, its `work.db` at 1 with a row, and an update to `c2` that stops at CUT.
fn stopped_at(b: &saman::Blocking, d: &Path, cut: Cut) -> Fake {
    let fake = Fake::new(d);
    done(fake.update(b, &fake.from(&build(b, d, "c1"))), &fake);
    old_file(b, &fake.env);
    *fake.schemas.borrow_mut() = vec![&AT_2];
    fake.cut_at.set(Some(cut));
    let (_, _, why) = refused_with(fake.update(b, &fake.from(&build(b, d, "c2"))), &fake);
    assert_eq!(why, "cut", "{cut:?}: {}", fake.said());
    fake.cut_at.set(None);
    fake
}

/// The cuts of a forward update, each with whether the record names the new version then, whether it says that the
/// version passed its check, and whether the links name it.
const FORWARD: [(Cut, bool, bool, bool); 8] = [
    (Cut::Leased, false, true, false),
    (Cut::Copied(Kind::Work), false, true, false),
    (Cut::Applied, false, true, false),
    (Cut::Written, true, false, false),
    (Cut::Linked, true, false, true),
    (Cut::Started, true, false, true),
    (Cut::Checked, true, false, true),
    (Cut::Recorded, true, true, true),
];

#[test]
fn the_same_update_again_ends_it_from_each_stop() {
    saman::entry(|b| {
        for (cut, written, checked, linked) in FORWARD {
            let d = tempfile::tempdir().unwrap();
            let fake = stopped_at(b, d.path(), cut);
            let state = record(b, &fake);
            let named = if written { "c2" } else { "c1" };
            assert_eq!(
                state.current.id,
                version_id(named, &format!("b-{named}")),
                "{cut:?}"
            );
            assert_eq!(state.checked, checked, "{cut:?}");
            let links = if linked { "c2" } else { "c1" };
            assert_eq!(fake.current_commit(b), links, "{cut:?}");
            assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1), "{cut:?}");

            done(fake.update(b, &fake.from(&build(b, d.path(), "c2"))), &fake);
            assert_eq!(fake.current_commit(b), "c2", "{cut:?}");
            let state = record(b, &fake);
            assert!(state.checked, "{cut:?}");
            assert_eq!(
                state.before.map(|v| v.id),
                Some(version_id("c1", "b-c1")),
                "{cut:?}"
            );
            assert_eq!(look(b, &work_now(b, &fake.env)), (Some(2), 1), "{cut:?}");
            assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1), "{cut:?}");
            // a copy that a stop left before the write is in no record: it is said and stays
            let abandoned = matches!(cut, Cut::Copied(_) | Cut::Applied);
            assert_eq!(
                folders(b, &fake).len(),
                if abandoned { 2 } else { 1 },
                "{cut:?}: {:?}",
                folders(b, &fake)
            );
            assert_eq!(
                fake.said().contains("is not in the record"),
                abandoned,
                "{cut:?}: {}",
                fake.said()
            );
        }
    })
    .unwrap();
}

#[test]
fn a_back_from_each_stop_serves_the_old_folder_or_changes_nothing() {
    saman::entry(|b| {
        for (cut, written, _, _) in FORWARD {
            let d = tempfile::tempdir().unwrap();
            let fake = stopped_at(b, d.path(), cut);
            let end = fake.update(b, &back_args());
            if written {
                done(end, &fake);
            } else {
                let (at, _, why) = refused_with(end, &fake);
                assert_eq!(at, Step::Choose, "{cut:?}: {why}");
            }
            assert_eq!(fake.current_commit(b), "c1", "{cut:?}");
            assert_eq!(work_now(b, &fake.env), first_work(&fake.env), "{cut:?}");
            assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1), "{cut:?}");
        }
    })
    .unwrap();
}

#[test]
fn a_stop_inside_a_back_is_ended_by_the_next_command() {
    saman::entry(|b| {
        for (cut, written, linked) in [
            (Cut::Prepared, false, false),
            (Cut::BackWritten, true, false),
            (Cut::BackLinked, true, true),
            (Cut::BackStarted, true, true),
        ] {
            let d = tempfile::tempdir().unwrap();
            let (fake, newer) = installed_twice(b, d.path());
            fake.cut_at.set(Some(cut));
            let (_, _, why) = refused_with(fake.update(b, &back_args()), &fake);
            assert_eq!(why, "cut", "{cut:?}: {}", fake.said());
            fake.cut_at.set(None);
            let named = if written { "c1" } else { "c2" };
            assert_eq!(
                record(b, &fake).current.id,
                version_id(named, &format!("b-{named}")),
                "{cut:?}"
            );
            let links = if linked { "c1" } else { "c2" };
            assert_eq!(fake.current_commit(b), links, "{cut:?}");
            assert_eq!(look(b, &newer), (Some(2), 1), "{cut:?}");

            // before the write the way back is asked again; after it any update reads the record first
            let next = if written {
                fake.from(&build(b, d.path(), "c1"))
            } else {
                back_args()
            };
            let end = fake.update(b, &next);
            assert!(matches!(end, UpdateEnd::Done { .. }), "{cut:?}: {end:?}");
            assert_eq!(fake.current_commit(b), "c1", "{cut:?}");
            assert_eq!(work_now(b, &fake.env), first_work(&fake.env), "{cut:?}");
            assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1), "{cut:?}");
            assert_eq!(look(b, &newer), (Some(2), 1), "{cut:?}: what was left");
        }
    })
    .unwrap();
}

#[test]
fn a_second_migration_that_stops_is_tried_again_and_goes_back_to_the_second_version() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, second) = installed_twice(b, d.path());
        *fake.schemas.borrow_mut() = vec![&AT_3];
        fake.cut_at.set(Some(Cut::Applied));
        let third = build(b, d.path(), "c3");
        refused_with(fake.update(b, &fake.from(&third)), &fake);
        fake.cut_at.set(None);
        done(fake.update(b, &fake.from(&third)), &fake);
        assert_eq!(look(b, &work_now(b, &fake.env)), (Some(3), 1));
        assert_eq!(look(b, &second), (Some(2), 1));
        // the third checked update removes the first version's file: no version of the record names it
        assert!(!eitri::fs::present(b, first_work(&fake.env)));
        done(fake.update(b, &back_args()), &fake);
        assert_eq!(fake.current_commit(b), "c2");
        assert_eq!(work_now(b, &fake.env), second);
        assert_eq!(look(b, &second), (Some(2), 1));
    })
    .unwrap();
}

/// A build of COMMIT from before the store folders: its program reads no record.
fn build_before_folders(b: &saman::Blocking, d: &Path, commit: &str) -> PathBuf {
    let dir = build(b, d, commit);
    let mut m = Manifest::read(b, &dir).unwrap();
    m.state_form = 0;
    m.write(b, &dir).unwrap();
    dir
}

/// An install as the last version before the store folders left it: `c1`, no record, and a `work.db` at 1.
fn without_a_record(b: &saman::Blocking, d: &Path) -> Fake {
    let fake = Fake::new(d);
    done(
        fake.update(b, &fake.from(&build_before_folders(b, d, "c1"))),
        &fake,
    );
    eitri::fs::remove_file(b, install::path(&paths::data_dir(&fake.env))).unwrap();
    old_file(b, &fake.env);
    fake
}

#[test]
fn an_install_with_no_record_goes_forward_and_back_and_forward() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = without_a_record(b, d.path());
        *fake.schemas.borrow_mut() = vec![&AT_2];
        let second = build(b, d.path(), "c2");
        done(fake.update(b, &fake.from(&second)), &fake);
        let before = record(b, &fake).before.expect("a way back");
        assert_eq!((before.id.as_str(), before.form), ("c1-b-c1", 0));
        assert_eq!(look(b, &work_now(b, &fake.env)), (Some(2), 1));
        assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1));

        done(fake.update(b, &back_args()), &fake);
        assert_eq!(fake.current_commit(b), "c1");
        assert_eq!(fake.layout.previous_id(b), None);
        assert_eq!(work_now(b, &fake.env), first_work(&fake.env));
        assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1));

        done(fake.update(b, &fake.from(&second)), &fake);
        assert_eq!(look(b, &work_now(b, &fake.env)), (Some(2), 1));
    })
    .unwrap();
}

// after a way back to a version from before the folders, that version's own update turns the links and writes no record:
// the record names another version then, and says nothing
#[test]
fn an_update_by_an_older_program_after_a_back_is_the_version_that_the_next_update_starts_from() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = without_a_record(b, d.path());
        *fake.schemas.borrow_mut() = vec![&AT_2];
        done(fake.update(b, &fake.from(&build(b, d.path(), "c2"))), &fake);
        done(fake.update(b, &back_args()), &fake);
        // what the older program's update leaves: a version folder and the links
        let theirs = build_before_folders(b, d.path(), "c9");
        let id = version_id("c9", "b-c9");
        copy_tree(b, &theirs, &fake.layout.version(&id));
        swap(b, &fake.layout, &id).unwrap();

        *fake.schemas.borrow_mut() = vec![&AT_2];
        done(fake.update(b, &fake.from(&build(b, d.path(), "c3"))), &fake);
        assert_eq!(record(b, &fake).before.map(|v| v.id), Some(id));
        assert_eq!(look(b, &work_now(b, &fake.env)), (Some(2), 1));
        done(fake.update(b, &back_args()), &fake);
        assert_eq!(fake.current_commit(b), "c9");
        assert_eq!(work_now(b, &fake.env), first_work(&fake.env));
        assert_eq!(look(b, &first_work(&fake.env)), (Some(1), 1));
    })
    .unwrap();
}

#[test]
fn a_back_with_no_record_over_changed_stores_names_the_older_programs_own_way_back() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = without_a_record(b, d.path());
        // the update of an older program: the next version folder, whose stores have other numbers, and the links
        let theirs = build_before_folders(b, d.path(), "c2");
        let mut m = Manifest::read(b, &theirs).unwrap();
        m.schemas.insert("work.db".into(), 99);
        m.write(b, &theirs).unwrap();
        let id = version_id("c2", "b-c2");
        copy_tree(b, &theirs, &fake.layout.version(&id));
        swap(b, &fake.layout, &id).unwrap();

        let (at, code, why) = refused_with(fake.update(b, &back_args()), &fake);
        assert_eq!((at, code), (Step::Choose, 2), "{why}");
        let program = fake.layout.version("c1-b-c1").join("bin").join(NEW);
        assert!(
            why.contains(&format!("`{} update --back`", program.display())),
            "{why}"
        );
        assert_eq!(fake.current_commit(b), "c2");
    })
    .unwrap();
}

// ---- the real binary

/// The record of the install in DATA: the version ID alone serves, its stores at their first places.
fn name_current(b: &saman::Blocking, data: &Path, id: &str, linked: bool) {
    let state = State {
        form: install::FORM,
        needs: install::FORM,
        current: Version::new(id, install::FORM, |_| Folder::default()),
        checked: true,
        before: None,
        left: None,
        held: Vec::new(),
        retired: Vec::new(),
        held_versions: Vec::new(),
        linked,
    };
    eitri::fs::create_dir_all(b, data).unwrap();
    eitri::replace_file(
        b,
        &install::path(data),
        &serde_json::to_vec(&state).unwrap(),
    )
    .unwrap();
}

fn run(b: &saman::Blocking, root: &HubRoot, program: &Path, args: &[&str]) -> (bool, String) {
    let out = holl::proc::Command::new(program)
        .args(args)
        .env_clear()
        .envs(root.vars())
        .output(b)
        .unwrap();
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (out.status.success(), said)
}

#[test]
fn a_program_that_is_not_current_does_not_serve_the_stores() {
    saman::entry(|b| {
        let root = HubRoot::new(b);
        name_current(b, &root.dir.path().join("d"), "another-build", true);
        let parent = std::process::id().to_string();
        let args = ["serve", "--foreground", "--parent-pid", &parent];
        let (ok, said) = run(b, &root, Path::new(BIN), &args);
        assert!(!ok, "{said}");
        assert!(said.contains("does not serve these stores"), "{said}");
        assert!(said.contains("another-build"), "{said}");
        assert!(said.contains("`drgnx ensure`"), "{said}");
        let hub = root.dir.path().join("s/drgnx/hub");
        for store in ["runtime.db", "jobs.db", "decisions.db"] {
            assert!(!eitri::fs::present(b, hub.join(store)), "{store}: {said}");
        }
    })
    .unwrap();
}

// a stop between the write of the record and the links: `ensure` of the older program makes the links and starts the
// current one
#[test]
fn ensure_makes_the_links_of_the_record_and_starts_the_current_program() {
    saman::entry(|b| {
        let root = HubRoot::new(b);
        let data = root.dir.path().join("d");
        let (ok, said) = run(b, &root, Path::new(BIN), &["version", "--json"]);
        assert!(ok, "{said}");
        let version: Value = serde_json::from_str(said.trim()).unwrap();
        let text = |key: &str| version[key].as_str().unwrap_or_default().to_string();
        let own = version_id(&text("commit"), &text("build_id"));
        let layout = Layout::new(&data);
        eitri::fs::create_dir_all(b, layout.version(&own).join("bin")).unwrap();
        eitri::fs::copy(b, BIN, layout.version(&own).join("bin").join(NEW)).unwrap();
        let dir = layout.version(&own).display().to_string();
        let (ok, said) = run(b, &root, Path::new(BIN), &["version", "--manifest", &dir]);
        assert!(ok, "{said}");
        eitri::fs::create_dir_all(b, layout.version("older").join("bin")).unwrap();
        eitri::fs::write(b, layout.version("older").join("bin").join(NEW), "").unwrap();
        swap(b, &layout, "older").unwrap();
        name_current(b, &data, &own, false);

        let (ok, said) = run(b, &root, Path::new(BIN), &["ensure"]);
        let current = layout.current_id(b);
        let (stopped, why) = run(b, &root, Path::new(BIN), &["stop"]);
        assert!(ok, "{said}");
        assert_eq!(current.as_deref(), Some(own.as_str()), "{said}");
        assert!(stopped, "{why}");
    })
    .unwrap();
}
