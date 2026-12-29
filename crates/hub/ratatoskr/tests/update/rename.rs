//! The rename of the hub's program, `ratatoskr` to `drgnx`: an update from an install of before it, the way back, a
//! stop between two links, and an agent file that does not read.
//!
//! test-pattern: sandbox (D): the parent's played host over a real install layout in a temp folder.

use super::*;

/// An install, at c0, of a build of before the rename, in a fresh home.
fn installed_old(b: &saman::Blocking, d: &Path) -> Fake {
    let fake = Fake::new(d);
    let c0 = build_named(b, d, "c0", OLD);
    let end = fake.update(b, &fake.from(&c0));
    assert!(
        matches!(end, UpdateEnd::Done { .. }),
        "{end:?} {}",
        fake.said()
    );
    fake
}

/// Whether NAME has its link in the data folder, and its link in the user's bin folder.
fn links_of(b: &saman::Blocking, fake: &Fake, d: &Path, name: &str) -> (bool, bool) {
    (
        eitri::fs::read_link(b, layout_bin(fake, name)).is_ok(),
        eitri::fs::read_link(b, user_bin(d).join(name)).is_ok(),
    )
}

/// The program that the last start of the hub ran.
fn last_started(fake: &Fake) -> Option<String> {
    fake.called()
        .iter()
        .rev()
        .find_map(|c| c.strip_prefix("program ").map(str::to_string))
}

fn back_args() -> Args {
    Args {
        back: true,
        accept_loss: true,
        ..Args::default()
    }
}

#[test]
fn an_update_from_the_old_name_leaves_only_the_new_links() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = installed_old(b, d.path());
        assert_eq!(links_of(b, &fake, d.path(), OLD), (true, true));
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c1")));
        assert_eq!(end, UpdateEnd::Done { warnings: 0 }, "{}", fake.said());
        assert_eq!(links_of(b, &fake, d.path(), NEW), (true, true));
        assert_eq!(links_of(b, &fake, d.path(), OLD), (false, false));
        assert_eq!(
            last_started(&fake),
            Some(layout_bin(&fake, NEW).display().to_string())
        );
    })
    .unwrap();
}

#[test]
fn a_file_of_the_user_with_the_old_name_stays_and_is_named() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let mine = user_bin(d.path()).join(OLD);
        eitri::fs::create_dir_all(b, mine.parent().unwrap()).unwrap();
        eitri::fs::write(b, &mine, "#!/bin/sh\necho mine\n").unwrap();
        let fake = installed_old(b, d.path());
        fake.said.borrow_mut().clear();
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c1")));
        assert_eq!(end, UpdateEnd::Done { warnings: 1 }, "{}", fake.said());
        assert_eq!(
            eitri::fs::read_to_string(b, &mine).unwrap(),
            "#!/bin/sh\necho mine\n"
        );
        let named = mine.display().to_string();
        assert!(
            fake.said()
                .lines()
                .any(|l| l.contains(&named) && l.contains("not changed")),
            "{}",
            fake.said()
        );
        assert_eq!(links_of(b, &fake, d.path(), OLD), (false, false));
    })
    .unwrap();
}

#[test]
fn back_to_the_old_name_makes_the_old_links_and_starts_that_program() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = installed_old(b, d.path());
        fake.update(b, &fake.from(&build(b, d.path(), "c1")));
        let c1 = fake.layout.version(&fake.layout.current_id(b).unwrap());
        fake.said.borrow_mut().clear();
        let end = fake.update(b, &back_args());
        assert!(
            matches!(end, UpdateEnd::Done { .. }),
            "{end:?} {}",
            fake.said()
        );
        assert_eq!(fake.current_commit(b), "c0");
        assert_eq!(links_of(b, &fake, d.path(), OLD), (true, true));
        assert_eq!(links_of(b, &fake, d.path(), NEW), (false, false));
        assert_eq!(
            last_started(&fake),
            Some(layout_bin(&fake, OLD).display().to_string())
        );
        let forward = format!(
            "{} update --from {}",
            c1.join("bin").join(NEW).display(),
            c1.display()
        );
        assert!(fake.said().contains(&forward), "{}", fake.said());
    })
    .unwrap();
}

#[test]
fn a_new_build_that_does_not_start_rolls_back_to_the_old_name() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = installed_old(b, d.path());
        let c1 = build(b, d.path(), "c1");
        *fake.says_commit.borrow_mut() = Some("not-c1".into());
        fake.calls.borrow_mut().clear();
        let end = fake.update(b, &fake.from(&c1));
        assert!(
            matches!(end, UpdateEnd::RolledBack { .. }),
            "{end:?} {}",
            fake.said()
        );
        // the new build was started by its own name, and then the old one by its own
        let new = format!("program {}", layout_bin(&fake, NEW).display());
        assert!(fake.called().contains(&new), "{:?}", fake.called());
        assert_eq!(
            last_started(&fake),
            Some(layout_bin(&fake, OLD).display().to_string())
        );
        assert_eq!(links_of(b, &fake, d.path(), OLD), (true, true));
        assert_eq!(links_of(b, &fake, d.path(), NEW), (false, false));
    })
    .unwrap();
}

#[test]
fn an_old_build_with_an_editor_is_still_the_old_program() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let c0 = build_named(b, d.path(), "c0", OLD);
        // before the rename, `bin/drgnx` was the editor
        let editor = c0.join("bin").join(NEW);
        eitri::fs::write(b, &editor, "#!/bin/sh\nexit 0\n").unwrap();
        let exec = std::os::unix::fs::PermissionsExt::from_mode(0o755);
        eitri::fs::set_permissions(b, &editor, exec).unwrap();
        copy_tree(b, &shipped_icons(), &c0.join("share/icons"));
        let mut m = Manifest::compute(b, &c0, "b-c0").unwrap();
        m.commit = "c0".into();
        m.write(b, &c0).unwrap();
        let fake = Fake::new(d.path());
        let end = fake.update(b, &fake.from(&c0));
        assert!(
            matches!(end, UpdateEnd::Done { .. }),
            "{end:?} {}",
            fake.said()
        );
        let id = fake.layout.current_id(b).unwrap();
        assert_eq!(holl::update::swap::program_of(b, &fake.layout, &id), OLD);
        assert_eq!(fake.layout.stable_of(b), layout_bin(&fake, OLD));
    })
    .unwrap();
}

#[test]
fn a_second_run_after_a_stop_between_the_links_completes_them() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = installed_old(b, d.path());
        let c1 = build(b, d.path(), "c1");
        fake.update(b, &fake.from(&c1));
        // as after a stop between the links: the old pair is still there, the new pair is not
        for name in [OLD, NEW] {
            for link in [layout_bin(&fake, name), user_bin(d.path()).join(name)] {
                if eitri::fs::read_link(b, &link).is_ok() {
                    eitri::fs::remove_file(b, &link).unwrap();
                }
            }
        }
        let target = format!("../current/bin/{OLD}");
        eitri::fs::symlink(b, target, layout_bin(&fake, OLD)).unwrap();
        eitri::fs::symlink(b, layout_bin(&fake, OLD), user_bin(d.path()).join(OLD)).unwrap();
        let end = fake.update(b, &fake.from(&c1));
        assert!(
            matches!(end, UpdateEnd::Done { .. }),
            "{end:?} {}",
            fake.said()
        );
        assert_eq!(links_of(b, &fake, d.path(), NEW), (true, true));
        assert_eq!(links_of(b, &fake, d.path(), OLD), (false, false));
    })
    .unwrap();
}

#[test]
fn an_update_with_an_unreadable_agent_file_ends_well_and_warns() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let fake = installed_old(b, d.path());
        let file = d.path().join("home/.claude.json");
        eitri::fs::write(b, &file, "{ not json").unwrap();
        fake.said.borrow_mut().clear();
        let end = fake.update(b, &fake.from(&build(b, d.path(), "c1")));
        assert!(
            matches!(end, UpdateEnd::Done { .. }),
            "{end:?} {}",
            fake.said()
        );
        assert_eq!(end.code(), 0);
        let command = format!("{NEW} agents setup --kind claude --user");
        assert!(fake.said().contains(&command), "{}", fake.said());
        assert_eq!(eitri::fs::read_to_string(b, &file).unwrap(), "{ not json");
    })
    .unwrap();
}
