//! The `std::fs`-shaped calls of `eitri::fs` (the blocking-IO lint of docs/develop/standards/files.md): each takes the
//! token and does what the `std` call does, and its `_async` form gives the same result from a runtime.
//! test-pattern: D (a temp folder; each call checked against the files it leaves).

use std::io::{ErrorKind, Read};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

use eitri::fs;

/// The names a folder's entries give, sorted.
fn names(entries: fs::Entries) -> Vec<String> {
    let mut all: Vec<String> = entries
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    all.sort();
    all
}

#[test]
fn each_call_does_what_std_does() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path();
    saman::entry(|b| {
        fs::create_dir(b, root.join("a")).unwrap();
        let again = fs::create_dir(b, root.join("a")).unwrap_err();
        assert_eq!(again.kind(), ErrorKind::AlreadyExists);
        fs::create_dir_all(b, root.join("b/c/d")).unwrap();
        fs::create_dir_all(b, root.join("b/c/d")).unwrap();
        assert!(root.join("b/c/d").is_dir());

        fs::write(b, root.join("f"), b"hello").unwrap();
        assert_eq!(fs::metadata(b, root.join("f")).unwrap().len(), 5);
        assert_eq!(fs::copy(b, root.join("f"), root.join("g")).unwrap(), 5);
        fs::hard_link(b, root.join("f"), root.join("h")).unwrap();
        fs::symlink(b, "f", root.join("l")).unwrap();
        assert!(
            fs::symlink_metadata(b, root.join("l"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert!(!fs::metadata(b, root.join("l")).unwrap().is_symlink());
        assert_eq!(fs::read_link(b, root.join("l")).unwrap(), Path::new("f"));
        assert_eq!(
            fs::canonicalize(b, root.join("l")).unwrap(),
            std::fs::canonicalize(root.join("f")).unwrap()
        );
        assert!(fs::exists(b, root.join("f")).unwrap());
        assert!(!fs::exists(b, root.join("none")).unwrap());
        assert_eq!(
            fs::metadata(b, root.join("none")).unwrap_err().kind(),
            ErrorKind::NotFound
        );

        fs::set_permissions(b, root.join("g"), std::fs::Permissions::from_mode(0o600)).unwrap();
        let mode = fs::metadata(b, root.join("g"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        // the system's word, as an open for writing gets it (a root process may write a file of any mode)
        for mode in [0o600, 0o400] {
            let to = std::fs::Permissions::from_mode(mode);
            fs::set_permissions(b, root.join("g"), to).unwrap();
            let opens = std::fs::OpenOptions::new()
                .append(true)
                .open(root.join("g"))
                .is_ok();
            assert_eq!(fs::may_write(b, root.join("g")), opens, "{mode:o}");
        }
        assert!(!fs::may_write(b, root.join("none")));
        let mut text = String::new();
        fs::open(b, root.join("g"))
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "hello");
        assert_eq!(fs::read(b, root.join("g")).unwrap(), b"hello");
        assert_eq!(
            names(fs::read_dir(b, root).unwrap()),
            ["a", "b", "f", "g", "h", "l"]
        );
        assert_eq!(
            fs::read_dir(b, root.join("none")).err().unwrap().kind(),
            ErrorKind::NotFound
        );

        fs::remove_file(b, root.join("g")).unwrap();
        // the link is removed, not what it names
        fs::remove_file(b, root.join("l")).unwrap();
        assert!(root.join("f").is_file() && !root.join("g").exists());
        fs::remove_dir(b, root.join("a")).unwrap();
        assert_eq!(
            fs::remove_dir(b, root.join("b")).unwrap_err().kind(),
            ErrorKind::DirectoryNotEmpty
        );
        fs::remove_dir_all(b, root.join("b")).unwrap();
        assert_eq!(names(fs::read_dir(b, root).unwrap()), ["f", "h"]);
    })
    .unwrap();
}

#[test]
fn each_async_form_gives_what_its_call_gives() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    let exec = saman::Executor::new(1).unwrap();
    exec.block_on(async {
        fs::create_dir_async(root.join("a")).await.unwrap();
        let again = fs::create_dir_async(root.join("a")).await.unwrap_err();
        assert_eq!(again.kind(), ErrorKind::AlreadyExists);
        fs::create_dir_all_async(root.join("b/c/d")).await.unwrap();
        assert!(root.join("b/c/d").is_dir());

        fs::write_async(root.join("f"), b"hello").await.unwrap();
        assert_eq!(fs::metadata_async(root.join("f")).await.unwrap().len(), 5);
        assert_eq!(
            fs::copy_async(root.join("f"), root.join("g"))
                .await
                .unwrap(),
            5
        );
        fs::hard_link_async(root.join("f"), root.join("h"))
            .await
            .unwrap();
        fs::symlink_async("f", root.join("l")).await.unwrap();
        assert!(
            fs::symlink_metadata_async(root.join("l"))
                .await
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_link_async(root.join("l")).await.unwrap(),
            Path::new("f")
        );
        assert_eq!(
            fs::canonicalize_async(root.join("l")).await.unwrap(),
            std::fs::canonicalize(root.join("f")).unwrap()
        );
        assert!(fs::exists_async(root.join("f")).await.unwrap());
        assert!(!fs::exists_async(root.join("none")).await.unwrap());

        fs::set_permissions_async(root.join("g"), std::fs::Permissions::from_mode(0o600))
            .await
            .unwrap();
        let mode = fs::metadata_async(root.join("g"))
            .await
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
        let mut text = String::new();
        fs::open_async(root.join("g"))
            .await
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "hello");
        assert_eq!(
            names(fs::read_dir_async(&root).await.unwrap()),
            ["a", "b", "f", "g", "h", "l"]
        );

        fs::remove_file_async(root.join("g")).await.unwrap();
        fs::remove_file_async(root.join("l")).await.unwrap();
        assert!(root.join("f").is_file());
        fs::remove_dir_async(root.join("a")).await.unwrap();
        fs::remove_dir_all_async(root.join("b")).await.unwrap();
        assert_eq!(names(fs::read_dir_async(&root).await.unwrap()), ["f", "h"]);
    });
}
