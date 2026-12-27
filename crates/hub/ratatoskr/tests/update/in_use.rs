//! A store that another program writes, at an update and at `--back`: nothing is written under it, and the words name the
//! process.
//!
//! test-pattern: sandbox (D): the parent's played host over real store files in a temp folder. The other program's hold is a
//! real lock on the store's `.writer` file, as the kernel gives it to any process.

use super::*;
use crate::support::{Hub, Root as HubRoot};
use holl::update::guard;
use std::io::Write;
use std::rc::Rc;

const HOLDER: &str = "4242";

/// The lock file of the store at FILE.
fn writer_file(file: &Path) -> PathBuf {
    let mut name = file.as_os_str().to_owned();
    name.push(".writer");
    PathBuf::from(name)
}

/// The store at FILE held for writing by a program that calls itself [`HOLDER`], until the value drops.
fn held(b: &saman::Blocking, file: &Path) -> eitri::LockFile {
    let mut f = eitri::open_lock(b, &writer_file(file), 0o600).unwrap();
    f.try_lock().unwrap();
    f.set_len(0).unwrap();
    write!(f, "{HOLDER}").unwrap();
    f
}

fn names_it(why: &str, file: &Path) {
    assert!(why.contains(&file.display().to_string()), "{why}");
    assert!(why.contains(&format!("process {HOLDER}")), "{why}");
    assert!(why.contains(&format!("`kill {HOLDER}`")), "{why}");
    assert!(why.contains(stig::Xdg::Runtime.var()), "{why}");
    assert!(why.contains("drgnx stop"), "{why}");
}

pub(super) fn refused_with(end: UpdateEnd, fake: &Fake) -> (Step, i32, String) {
    match end {
        UpdateEnd::Refused { at, code, why } => (at, code, why),
        other => panic!("{other:?}: {}", fake.said()),
    }
}

pub(super) fn done(end: UpdateEnd, fake: &Fake) {
    assert!(
        matches!(end, UpdateEnd::Done { .. }),
        "{end:?}: {}",
        fake.said()
    );
}

pub(super) fn back_args() -> Args {
    Args {
        back: true,
        accept_loss: true,
        ..Args::default()
    }
}

#[test]
fn a_hub_that_this_shell_cannot_see_stops_an_update_and_a_back_before_anything_changes() {
    saman::entry(|b| {
        for back in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let (fake, file) = installed_twice(b, d.path());
            fake.running.set(false);
            fake.calls.borrow_mut().clear();
            let hub = held(b, &file);
            let args = if back {
                back_args()
            } else {
                fake.from(&build(b, d.path(), "c3"))
            };
            let (at, code, why) = refused_with(fake.update(b, &args), &fake);
            assert_eq!((at, code), (Step::Lock, 3), "{why}");
            names_it(&why, &file);
            assert!(why.contains("nothing changed"), "{why}");
            assert!(why.contains("run this command again"), "{why}");
            assert_eq!(fake.current_commit(b), "c2");
            for call in ["stop", "hold-lock"] {
                assert!(!fake.called().contains(&call.to_string()), "{call}");
            }
            // the same command after that hub has ended
            drop(hub);
            done(fake.update(b, &args), &fake);
        }
    })
    .unwrap();
}

// a lock file with a PID in it and no holder is what a killed hub leaves
#[test]
fn a_lock_file_that_a_dead_hub_left_stops_no_update_and_no_back() {
    saman::entry(|b| {
        for running in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let (fake, file) = installed_twice(b, d.path());
            fake.running.set(running);
            eitri::fs::write(b, writer_file(&file), HOLDER).unwrap();
            done(fake.update(b, &fake.from(&build(b, d.path(), "c3"))), &fake);
            eitri::fs::write(b, writer_file(&file), HOLDER).unwrap();
            done(fake.update(b, &back_args()), &fake);
        }
    })
    .unwrap();
}

#[test]
fn a_process_that_ends_a_moment_after_its_hub_is_waited_for() {
    saman::entry(|b| {
        for back in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let (fake, file) = installed_twice(b, d.path());
            fake.paused.set(Duration::ZERO);
            let looks = Cell::new(3u32);
            let left = Rc::new(RefCell::new(Some(held(b, &file))));
            let still = left.clone();
            *fake.on_pause.borrow_mut() = Some(Box::new(move || {
                looks.set(looks.get().saturating_sub(1));
                if looks.get() == 0 {
                    still.borrow_mut().take();
                }
            }));
            let args = if back {
                back_args()
            } else {
                fake.from(&build(b, d.path(), "c3"))
            };
            done(fake.update(b, &args), &fake);
            assert!(left.borrow().is_none(), "the update did not wait for it");
        }
    })
    .unwrap();
}

#[test]
fn a_process_that_outlives_its_hub_stops_the_update_and_the_hub_starts_again() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, file) = installed_twice(b, d.path());
        fake.calls.borrow_mut().clear();
        let _left = held(b, &file);
        let build = build(b, d.path(), "c3");
        let (at, code, why) = refused_with(fake.update(b, &fake.from(&build)), &fake);
        assert_eq!((at, code), (Step::Stop, 1), "{why}");
        names_it(&why, &file);
        assert_eq!(fake.current_commit(b), "c2");
        assert!(why.contains("run this command again"), "{why}");
        assert!(fake.running.get(), "the hub that the update stopped");
        assert!(fake.called().iter().all(|c| !c.starts_with("apply")));

        // `--back`: no store and no version has changed
        let (at, code, why) = refused_with(fake.update(b, &back_args()), &fake);
        assert_eq!((at, code), (Step::Stop, 1), "{why}");
        names_it(&why, &file);
        assert_eq!(fake.current_commit(b), "c2");
        assert_eq!(look(b, &file).0, Some(2), "not put back");
    })
    .unwrap();
}

#[test]
fn a_roll_back_puts_no_store_back_under_a_program_that_writes_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        done(fake.update(b, &fake.from(&build(b, d.path(), "c1"))), &fake);
        *fake.schemas.borrow_mut() = vec![&AT_2];
        let file = old_file(b, &fake.env);
        // the new hub answers with another commit, and a process of it holds the store from its start on
        *fake.says_commit.borrow_mut() = Some("other".into());
        let left = Rc::new(RefCell::new(None));
        let (keep, store) = (left.clone(), file.clone());
        *fake.on_start.borrow_mut() = Some(Box::new(move |b| {
            keep.borrow_mut().get_or_insert_with(|| held(b, &store));
        }));
        let build = build(b, d.path(), "c2");
        let (at, code, why) = refused_with(fake.update(b, &fake.from(&build)), &fake);
        assert_eq!((at, code), (Step::RollBack, 1), "{why}");
        names_it(&why, &file);
        assert!(why.contains("The hub is stopped"), "{why}");
        assert_eq!(fake.current_commit(b), "c2", "the store is of this version");
        assert_eq!(look(b, &file).0, Some(2), "not put back");
        assert!(!fake.running.get());
        assert!(!why.contains("run this command again"), "{why}");
        assert!(why.contains("`drgnx ensure`"), "{why}");
        assert!(why.contains("`drgnx update --back`"), "{why}");

        // what the text says works: the process has ended, and `--back` brings the old version and its store
        *fake.on_start.borrow_mut() = None;
        *fake.says_commit.borrow_mut() = None;
        left.borrow_mut().take();
        done(fake.update(b, &back_args()), &fake);
        assert_eq!(fake.current_commit(b), "c1");
        assert_eq!(look(b, &file), (Some(1), 1));
        assert!(fake.running.get());
    })
    .unwrap();
}

// [D] the update could not take the hub's lock, had copied nothing, and put back a copy that an earlier update of the same
// commit had left: all writes since then were gone, under a program that still wrote
#[test]
fn an_update_that_does_not_get_the_lock_puts_no_older_copy_back() {
    saman::entry(|b| {
        for was_running in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let fake = Fake::new(d.path());
            done(fake.update(b, &fake.from(&build(b, d.path(), "c1"))), &fake);
            *fake.schemas.borrow_mut() = vec![&AT_2];
            let file = old_file(b, &fake.env);
            let old = urdr::schema::snapshot_path(&file, &fake.layout.backup_root(), "c2");
            eitri::fs::create_dir_all(b, old.parent().unwrap()).unwrap();
            eitri::fs::copy(b, &file, &old).unwrap();
            urdr::open_fixture(&file)
                .unwrap()
                .execute_batch("insert into t values (8);")
                .unwrap();
            fake.calls.borrow_mut().clear();
            fake.running.set(was_running);
            fake.lock_held.set(u32::MAX);
            fake.lock_after_stop.set(u32::MAX);
            let build = build(b, d.path(), "c2");
            let (at, code, why) = refused_with(fake.update(b, &fake.from(&build)), &fake);
            assert_eq!((at, code), (Step::Stop, 1), "{why}");
            assert!(why.contains("the hub's lock is still held"), "{why}");
            assert_eq!(look(b, &file), (Some(1), 2), "{}", fake.said());
            let started = fake.called().iter().any(|c| c.starts_with("start "));
            assert_eq!(started, was_running, "only a hub that the update stopped");
        }
    })
    .unwrap();
}

// a hub at its start holds its stores before it answers: the second question finds it
#[test]
fn a_hub_that_was_at_its_start_is_no_hub_that_this_shell_cannot_reach() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, file) = installed_twice(b, d.path());
        fake.silent_looks.set(1);
        let hub = RefCell::new(Some(held(b, &file)));
        *fake.on_pause.borrow_mut() = Some(Box::new(move || drop(hub.take())));
        done(fake.update(b, &fake.from(&build(b, d.path(), "c3"))), &fake);
    })
    .unwrap();
}

// the new version is current, did not pass its check, and could not be rolled back
#[test]
fn a_version_that_did_not_pass_is_never_told_as_done() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (fake, _) = installed_twice(b, d.path());
        *fake.says_commit.borrow_mut() = Some("other".into());
        // the new hub does not end, so it keeps the hub's lock
        fake.lock_after_stop.set(0);
        let build = build(b, d.path(), "c3");
        let args = Args {
            force: true,
            ..fake.from(&build)
        };
        *fake.on_check.borrow_mut() = Some(Box::new({
            let keep = fake.lock_after_stop.clone();
            move |_| keep.set(u32::MAX)
        }));
        let (at, code, why) = refused_with(fake.update(b, &args), &fake);
        assert_eq!((at, code), (Step::RollBack, 1), "{why}");
        assert!(!why.contains("The hub is stopped"), "{why}");
        for command in ["`drgnx stop`", "`drgnx update --back`", "`drgnx ensure`"] {
            assert!(why.contains(command), "{command}: {why}");
        }
        assert_eq!(fake.current_commit(b), "c3");

        let last = || {
            let data = paths::data_dir(&fake.env);
            eitri::fs::read_to_string(b, holl::update::last::path(&data)).unwrap()
        };
        let not_passed = |text: &str| text.contains("refused") && text.contains("rollback");
        assert!(not_passed(&last()), "{}", last());
        // `--back` is refused while the lock is held, and that hides nothing
        let (at, _, why) = refused_with(fake.update(b, &back_args()), &fake);
        assert_eq!(at, Step::Stop, "{why}");
        assert!(not_passed(&last()), "{}", last());
        // the same update again: not done
        let (at, code, why) = refused_with(fake.update(b, &args), &fake);
        assert_eq!((at, code), (Step::RollBack, 1), "{why}");
        assert!(why.contains("did not pass its check"), "{why}");
        assert!(why.contains("`drgnx update --back`"), "{why}");
        assert!(not_passed(&last()), "{}", last());

        // the hub has ended: the way that the text names
        fake.lock_after_stop.set(0);
        fake.lock_held.set(0);
        *fake.says_commit.borrow_mut() = None;
        *fake.on_check.borrow_mut() = None;
        done(fake.update(b, &back_args()), &fake);
        assert_eq!(fake.current_commit(b), "c2");
    })
    .unwrap();
}

#[test]
fn an_update_to_the_version_that_is_there_says_when_no_hub_runs() {
    saman::entry(|b| {
        for running in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let (fake, _) = installed_twice(b, d.path());
            fake.running.set(running);
            fake.said.borrow_mut().clear();
            let end = fake.update(b, &fake.from(&build(b, d.path(), "c2")));
            let warnings = u32::from(!running);
            assert_eq!(end, UpdateEnd::Done { warnings }, "{}", fake.said());
            assert!(fake.said().contains("already at c2"), "{}", fake.said());
            assert_eq!(fake.said().contains("no hub runs"), !running);
            assert_eq!(fake.said().contains("`drgnx ensure`"), !running);
        }
    })
    .unwrap();
}

// the real hub, asked from a shell whose runtime folder is another one: its stores name it, and after a kill, when only
// the lock files are left, they name nobody
#[test]
fn the_stores_of_a_real_hub_name_its_process_until_it_ends() {
    saman::entry(|b| {
        let root = HubRoot::new(b);
        let mut vars = root.vars();
        for (k, v) in &mut vars {
            if k == stig::SYSTEM_RUNTIME_VAR {
                v.push_str("-other");
            }
        }
        let pairs: Vec<(&str, &str)> = vars.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        let env = Env::new(&pairs, 1000);
        let kinds: Vec<&Schema> = urdr::schema::all().collect();
        let mut hub = Hub::start(b, &root, 1);
        hub.wait_ready(b, &root.socket(b));
        let pid = hub.pid();
        // each kind asked alone: the hub's own processes hold some of the stores
        let holders: Vec<String> = kinds
            .iter()
            .filter_map(|k| guard::in_use(b, &env, &[*k]).unwrap())
            .map(|held| held.holder)
            .collect();
        assert!(holders.contains(&pid.to_string()), "{pid}: {holders:?}");
        // killed: it takes nothing back at its end
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        hub.wait_exit(b);
        skuld::wait_until("the hub's processes end after it", 30, || {
            guard::in_use(b, &env, &kinds)
                .unwrap()
                .is_none()
                .then_some(())
        });
        hub.end(b);
    })
    .unwrap();
}
