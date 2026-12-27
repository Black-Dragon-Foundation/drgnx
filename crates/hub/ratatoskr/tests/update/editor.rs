//! The editor in the install, at its edges: a build with the editor and then one without it, there and back, and a machine
//! that has not the libraries of a desktop.
//!
//! test-pattern: sandbox (D): the parent's played host over a real install layout in a temp folder.

use super::*;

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
        // forward again: all of it is there again
        done(fake.update(b, &back));
        assert_eq!(fake.current_commit(b), "c2");
        assert_eq!(shown(b, &fake, d.path()), (true, true, SIZES.len()));
    })
    .unwrap();
}

#[test]
fn a_desktop_entry_that_the_user_wrote_stays() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        fake.update(
            b,
            &fake.from(&build_with_editor(b, d.path(), "c1", 0, "fine")),
        );
        let entry = data_home(&fake).join("applications/drgnx.desktop");
        eitri::fs::write(b, &entry, "[Desktop Entry]\nName=mine\n").unwrap();
        fake.update(b, &fake.from(&build(b, d.path(), "c2")));
        assert_eq!(fake.current_commit(b), "c2");
        assert_eq!(
            eitri::fs::read_to_string(b, &entry).unwrap(),
            "[Desktop Entry]\nName=mine\n"
        );
    })
    .unwrap();
}

/// A server has none of a desktop's libraries, so the system's loader ends the editor with 127 and names the first one. The
/// hub is good there: the update goes on and says it. Every other failure of the editor rolls back, also another 127.
#[test]
fn a_machine_without_a_library_of_the_editor_keeps_its_update() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = Fake::new(d.path());
        let lacks = "drgnx-editor: error while loading shared libraries: libxkbcommon.so.0: cannot open shared object file";
        let b1 = build_with_editor(b, d.path(), "c1", 127, lacks);
        let end = fake.update(b, &fake.from(&b1));
        assert_eq!(end, UpdateEnd::Done { warnings: 1 }, "{}", fake.said());
        assert_eq!(fake.current_commit(b), "c1");
        assert!(fake.said().contains("libxkbcommon.so.0"), "{}", fake.said());

        let b2 = build_with_editor(b, d.path(), "c2", 127, "no such command");
        let end = fake.update(b, &fake.from(&b2));
        assert!(matches!(end, UpdateEnd::RolledBack { .. }), "{end:?}");
        assert_eq!(fake.current_commit(b), "c1");
    })
    .unwrap();
}
