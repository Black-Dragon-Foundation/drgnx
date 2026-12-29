//! `Env::find_program`: the program a bare name means on an environment's own `PATH` (the lookup `execvp` makes).

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use stig::Env;

/// A file NAME in DIR with MODE.
fn put(b: &saman::Blocking, dir: &Path, name: &str, mode: u32) -> PathBuf {
    eitri::fs::create_dir_all(b, dir).unwrap();
    let file = dir.join(name);
    eitri::fs::write(b, &file, "#!/bin/sh\n").unwrap();
    eitri::fs::set_permissions(b, &file, std::fs::Permissions::from_mode(mode)).unwrap();
    file
}

fn with_path(path: &str) -> Env {
    Env::new(&[("PATH", path)], 0)
}

#[test]
fn the_environments_own_path_decides_and_the_first_folder_with_the_file_wins() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (one, two) = (root.path().join("one"), root.path().join("two"));
        let in_two = put(b, &two, "prog", 0o755);
        let in_one = put(b, &one, "prog", 0o755);
        let path = format!("{}:{}", one.display(), two.display());
        assert_eq!(with_path(&path).find_program(b, "prog"), Some(in_one));
        // the other order: the other file
        let path = format!("{}:{}", two.display(), one.display());
        assert_eq!(with_path(&path).find_program(b, "prog"), Some(in_two));
        // a name no folder has is nothing
        assert_eq!(with_path(&path).find_program(b, "other"), None);
    })
    .unwrap();
}

#[test]
fn a_file_without_an_execute_bit_or_a_folder_is_skipped() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let (plain, runs) = (root.path().join("plain"), root.path().join("runs"));
        put(b, &plain, "prog", 0o644);
        eitri::fs::create_dir_all(b, plain.join("sub")).unwrap();
        let wanted = put(b, &runs, "prog", 0o755);
        let path = format!("{}:{}", plain.display(), runs.display());
        let env = with_path(&path);
        assert_eq!(env.find_program(b, "prog"), Some(wanted));
        // a folder of that name is no program
        assert_eq!(env.find_program(b, "sub"), None);
    })
    .unwrap();
}

#[test]
fn an_empty_entry_is_the_current_folder_and_no_path_is_nothing() {
    saman::entry(|b| {
        assert_eq!(
            with_path("/a::/b:").path_dirs(),
            Some(vec![
                PathBuf::from("/a"),
                PathBuf::from("."),
                PathBuf::from("/b"),
                PathBuf::from("."),
            ])
        );
        let none = Env::new(&[], 0);
        assert_eq!(none.path_dirs(), None);
        assert_eq!(none.find_program(b, "sh"), None);
    })
    .unwrap();
}
