//! The editor in the install, at its edges: a build with the editor and then one without it, there and back, and a machine
//! that has not the libraries of a desktop.
//!
//! test-pattern: sandbox (D): the parent's played host over a real install layout in a temp folder.

use super::*;

/// How long the doctor's question may take here: more than a loaded machine needs for a shell line.
const ASK: Duration = Duration::from_secs(30);

const SIZES: [u32; 9] = [16, 24, 32, 48, 64, 128, 256, 512, 1024];

/// Whether the install shows the editor: its command link, its desktop entry, and how many of its icons.
fn shown(b: &saman::Blocking, fake: &Fake, d: &Path) -> (bool, bool, usize) {
    let data = data_home(fake);
    let icons = SIZES
        .iter()
        .filter(|n| {
            let icon = format!("icons/hicolor/{n}x{n}/apps/drgnx.png");
            eitri::fs::is_file(b, data.join(icon))
        })
        .count();
    (
        eitri::fs::read_link(b, user_bin(d).join("drgnx-editor")).is_ok(),
        eitri::fs::is_file(b, data.join("applications/drgnx.desktop")),
        icons,
    )
}

#[test]
fn back_to_a_build_with_no_editor_removes_what_the_update_made_for_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let done = |end: UpdateEnd| {
            assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        };
        done(fake.update(b, &fake.from(&build(b, d.path(), "c1"))));
        assert_eq!(shown(b, &fake, d.path()), (false, false, 0));
        let b2 = build_with_editor(b, d.path(), "c2", 0, "fine");
        done(fake.update(b, &fake.from(&b2)));
        assert_eq!(shown(b, &fake, d.path()), (true, true, SIZES.len()));

        let back = Args {
            back: true,
            accept_loss: true,
            ..Args::default()
        };
        done(fake.update(b, &back));
        assert_eq!(fake.current_commit(b), "c1");
        assert_eq!(shown(b, &fake, d.path()), (false, false, 0));
        // forward again, with an update: all of it is there again
        done(fake.update(b, &fake.from(&b2)));
        assert_eq!(fake.current_commit(b), "c2");
        assert_eq!(shown(b, &fake, d.path()), (true, true, SIZES.len()));
    })
    .unwrap();
}

/// The user's own files in the places of the editor's: an update names them and changes none, `--back` takes none out, and
/// an icon of a size that no build ships is none of ours.
#[test]
fn a_file_of_the_user_is_kept_and_named() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        fake.update(b, &fake.from(&build(b, d.path(), "c1")));
        let data = data_home(&fake);
        let mine = [
            "applications/drgnx.desktop",
            "icons/hicolor/64x64/apps/drgnx.png",
            "icons/hicolor/72x72/apps/drgnx.png",
        ]
        .map(|rel| data.join(rel));
        for file in &mine {
            eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
            eitri::fs::write(b, file, "mine").unwrap();
        }
        let b2 = build_with_editor(b, d.path(), "c2", 0, "fine");
        let end = fake.update(b, &fake.from(&b2));
        assert_eq!(end, UpdateEnd::Done { warnings: 2 }, "{}", fake.said());
        for named in &mine[..2] {
            let line = format!("{} is not drgnx's file", named.display());
            assert!(fake.said().contains(&line), "{}", fake.said());
        }
        // the next update names none of them again
        let b3 = build_with_editor(b, d.path(), "c3", 0, "fine");
        let end = fake.update(b, &fake.from(&b3));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        fake.update(b, &fake.from(&build(b, d.path(), "c4")));
        fake.update(b, &fake.from(&b3));
        fake.update(
            b,
            &Args {
                back: true,
                accept_loss: true,
                ..Args::default()
            },
        );
        assert_eq!(fake.current_commit(b), "c4");
        for file in &mine {
            assert_eq!(eitri::fs::read_to_string(b, file).unwrap(), "mine");
        }
        assert_eq!(
            shown(b, &fake, d.path()),
            (false, true, 1),
            "only the user's"
        );
    })
    .unwrap();
}

/// The line of the system's loader for a library that is not there, and for one that is too old.
const LACKS: &str = "drgnx-editor: error while loading shared libraries: libxkbcommon.so.0: cannot open shared object file";
const TOO_OLD: &str = "drgnx-editor: symbol lookup error: drgnx-editor: undefined symbol: xkb_new";
const NO_FONT: &str = "drgnx: self-check failed: no font was found for the ui role";

/// Where no editor worked before, a failure takes no editor from the user and the hub is good: each update goes on and says
/// it, whatever the reason, and `doctor` says it while it is so.
#[test]
fn a_machine_where_no_editor_worked_keeps_its_updates() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        for (commit, code, says) in [("c1", 127, LACKS), ("c2", 127, TOO_OLD), ("c3", 1, NO_FONT)] {
            let build = build_with_editor(b, d.path(), commit, code, says);
            let end = fake.update(b, &fake.from(&build));
            assert_eq!(end, UpdateEnd::Done { warnings: 1 }, "{}", fake.said());
            assert_eq!(fake.current_commit(b), commit);
            assert!(fake.said().contains(says), "{}", fake.said());
            let doctor = holl::update::editor::doctor(b, &fake.layout, ASK).unwrap();
            assert_eq!(doctor["state"], "fails", "{doctor}");
            assert!(doctor["line"].as_str().unwrap().contains(says), "{doctor}");
        }
        assert!(fake.running.get(), "the hub runs");

        // the machine is repaired: nothing to say
        let good = build_with_editor(b, d.path(), "c4", 0, "fine");
        fake.update(b, &fake.from(&good));
        let doctor = holl::update::editor::doctor(b, &fake.layout, ASK).unwrap();
        assert_eq!(doctor["state"], "works", "{doctor}");
    })
    .unwrap();
}

/// Where the editor of the version before works, the machine has what an editor needs: the new build is at fault.
#[test]
fn a_build_whose_editor_fails_after_one_that_works_rolls_back() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        fake.update(
            b,
            &fake.from(&build_with_editor(b, d.path(), "c1", 0, "fine")),
        );
        for (commit, code, says) in [("c2", 127, LACKS), ("c3", 127, TOO_OLD), ("c4", 1, NO_FONT)] {
            let build = build_with_editor(b, d.path(), commit, code, says);
            let end = fake.update(b, &fake.from(&build));
            assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
            assert_eq!(fake.current_commit(b), "c1");
        }
    })
    .unwrap();
}
