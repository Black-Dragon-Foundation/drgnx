//! The async forms of the crate root's calls (`<name>_async`): each runs its sync call on saman's `FS` class and gives
//! the same bytes, the same files and the same refusals (docs/develop/standards/files.md).
//! test-pattern: D (a temp folder; each form called from a runtime, its result checked against the files).

use std::io::{Read, Write};
use std::os::fd::AsFd;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::Path;

use eitri::{FsError, Kind};

fn put(path: &Path, bytes: &[u8]) {
    saman::entry(|b| eitri::fs::write(b, path, bytes))
        .unwrap()
        .unwrap();
}

#[test]
fn each_async_form_gives_what_its_call_gives() {
    let d = tempfile::tempdir().unwrap();
    let root = d.path().to_path_buf();
    let (a, link) = (root.join("a"), root.join("link"));
    put(&a, b"alpha");
    symlink(&a, &link).unwrap();
    std::fs::create_dir(root.join("sub")).unwrap();
    std::fs::create_dir(root.join("dir1")).unwrap();
    put(&root.join("dir1/x"), b"x");
    put(&root.join("place"), b"old bytes");
    let _listener = std::os::unix::net::UnixListener::bind(root.join("s")).unwrap();
    let dirfd = std::fs::File::open(&root).unwrap();
    let exec = saman::Executor::new(1).unwrap();
    exec.block_on(async {
        let fd = dirfd.as_fd();
        // reads
        assert_eq!(eitri::read_file_async(&a, 64).await.unwrap(), b"alpha");
        let r = eitri::read_file_async(&link, 64).await;
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        assert_eq!(eitri::read_string_async(&a, 64).await.unwrap(), "alpha");
        let r = eitri::read_string_async(&a, 2).await;
        assert!(matches!(r, Err(FsError::TooLarge { cap: 2 })), "{r:?}");
        let (bytes, before, after) = eitri::read_regular_meta_async(fd, Path::new("a"), 64)
            .await
            .unwrap();
        assert_eq!(
            (bytes.as_slice(), before.size, after.size),
            (&b"alpha"[..], 5, 5)
        );
        assert_eq!(
            eitri::read_under_async(&root, &a, 64).await.unwrap(),
            b"alpha"
        );
        let r = eitri::read_under_async(&root.join("sub"), &a, 64).await;
        assert!(matches!(r, Err(FsError::Escapes)), "{r:?}");
        assert_eq!(
            eitri::read_under_string_async(&root, &link, 64)
                .await
                .unwrap(),
            "alpha"
        );
        // opens
        let pinned = eitri::open_beneath_async(fd, Path::new("a"), Kind::File)
            .await
            .unwrap();
        assert!(!pinned.is_dir);
        let r = eitri::open_beneath_async(fd, Path::new("link"), Kind::File).await;
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        let mut text = String::new();
        eitri::open_read_async(&a)
            .await
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "alpha");
        let r = eitri::open_read_async(&link).await;
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        let mut text = String::new();
        eitri::open_following_async(&link)
            .await
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert_eq!(text, "alpha");
        assert!(eitri::open_existing_async(&a).await.is_ok());
        let r = eitri::open_existing_async(&root.join("none")).await;
        assert!(
            matches!(&r, Err(FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound),
            "{r:?}"
        );
        eitri::open_lock_async(&root.join("lock"), 0o600)
            .await
            .unwrap();
        assert!(root.join("lock").is_file());
        let mut log = eitri::open_append_async(&root.join("log"), Some(0o644))
            .await
            .unwrap();
        log.write_all(b"line\n").unwrap();
        assert_eq!(
            eitri::read_string_async(&root.join("log"), 64)
                .await
                .unwrap(),
            "line\n"
        );
        eitri::create_exclusive_async(&root.join("new"), 0o600)
            .await
            .unwrap();
        let r = eitri::create_exclusive_async(&root.join("new"), 0o600).await;
        assert!(
            matches!(&r, Err(FsError::Io(e)) if e.kind() == std::io::ErrorKind::AlreadyExists),
            "{r:?}"
        );
        assert!(
            eitri::create_new_async(&root.join("db"), 0o600)
                .await
                .unwrap()
        );
        assert!(
            !eitri::create_new_async(&root.join("db"), 0o600)
                .await
                .unwrap()
        );
        // status
        assert_eq!(
            eitri::stat_beneath_async(fd, Path::new("a"))
                .await
                .unwrap()
                .size,
            5
        );
        let r = eitri::stat_in_async(fd, Path::new("link")).await;
        assert!(matches!(r, Err(FsError::Link { .. })), "{r:?}");
        let size = eitri::tree_blocks_async(&root.join("dir1"), || false)
            .await
            .unwrap();
        assert!(size.complete && size.bytes > 0, "{size:?}");
        // writes
        eitri::write_regular_async(fd, Path::new("w"), b"w1", 0o644)
            .await
            .unwrap();
        assert_eq!(
            eitri::read_string_async(&root.join("w"), 64).await.unwrap(),
            "w1"
        );
        eitri::replace_file_async(&root.join("r"), b"r1")
            .await
            .unwrap();
        assert_eq!(
            eitri::read_string_async(&root.join("r"), 64).await.unwrap(),
            "r1"
        );
        eitri::replace_file_mode_async(&root.join("m"), b"m", 0o600)
            .await
            .unwrap();
        let mode = std::fs::metadata(root.join("m"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        eitri::replace_via_async(&root.join("v.tmp"), &root.join("v"), b"v1")
            .await
            .unwrap();
        assert_eq!(
            eitri::read_string_async(&root.join("v"), 64).await.unwrap(),
            "v1"
        );
        eitri::write_in_place_async(&root.join("place"), b"new")
            .await
            .unwrap();
        assert_eq!(
            eitri::read_string_async(&root.join("place"), 64)
                .await
                .unwrap(),
            "new"
        );
        eitri::symlink_beneath_async(fd, Path::new("sl"), b"a")
            .await
            .unwrap();
        assert_eq!(std::fs::read_link(root.join("sl")).unwrap(), Path::new("a"));
        eitri::rename_dir_async(&root.join("dir1"), &root.join("dir2"))
            .await
            .unwrap();
        assert!(root.join("dir2/x").is_file());
        eitri::rename_file_async(&root.join("r"), &root.join("r2"))
            .await
            .unwrap();
        assert!(root.join("r2").is_file() && !root.join("r").exists());
        eitri::rename_socket_async(&root.join("s"), &root.join("s2"))
            .await
            .unwrap();
        assert!(root.join("s2").exists());
        let r = eitri::rename_file_async(&root.join("dir2"), &root.join("dir3")).await;
        assert!(matches!(r, Err(FsError::NotRegular)), "{r:?}");
        eitri::remove_tree_async(&root, Path::new("dir2"))
            .await
            .unwrap();
        assert!(!root.join("dir2").exists());
        // checks: a file in a temp folder is never trusted
        let r = eitri::trusted_program_async(&[a.as_path()]).await;
        assert!(matches!(r, Err(FsError::Untrusted { .. })), "{r:?}");
        let r = eitri::system_owned_file_async(&a, 999).await;
        assert!(matches!(r, Err(FsError::Untrusted { .. })), "{r:?}");
        let r = eitri::pin_system_owned_file_async(&a, 999).await;
        assert!(matches!(r, Err(FsError::Untrusted { .. })), "{r:?}");
        let r = eitri::root_only_file_async(&a).await;
        assert!(matches!(r, Err(FsError::Untrusted { .. })), "{r:?}");
    });
}
