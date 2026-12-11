//! Programs that only root can change: root-owned, not group- or world-writable, in root-owned directories up to
//! `/`, found among fixed candidates and never through `PATH` (Task 1).

use std::io::ErrorKind;
use std::path::{Component, Path, PathBuf};

use rustix::fs::{Mode, fstat};

use crate::open::open_path;
use crate::{FsError, Kind, Pinned};

/// A program only root can change, and the identity it was checked under.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrustedProgram {
    pub path: PathBuf,
    pub dev: u64,
    pub ino: u64,
}

const WHY_NOT_ABSOLUTE: &str = "not an absolute path without `.` and `..` components";
const WHY_LINK: &str = "a link in its path";
const WHY_NOT_FOUND: &str = "not found";
const WHY_CANNOT_OPEN: &str = "cannot be opened";
const WHY_NOT_REGULAR: &str = "not a regular file";
const WHY_NOT_EXECUTABLE: &str = "no execute bit";
const WHY_NOT_ROOT: &str = "not owned by root";
const WHY_WRITABLE: &str = "group- or world-writable";
const WHY_PARENT_NOT_ROOT: &str = "a parent directory is not owned by root";
const WHY_PARENT_WRITABLE: &str = "a parent directory is group- or world-writable";
const WHY_NOT_SYSTEM: &str = "not owned by root or a system account";
const WHY_PARENT_NOT_SYSTEM: &str = "a parent directory is not owned by root or a system account";
const WHY_CHANGED: &str = "its path changed while it was checked";
const WHY_NO_CANDIDATE: &str = "no candidate given";

/// The first of `candidates` that only root can change, never looked up through `PATH`:
/// - an absolute path with no `.` or `..` component, opened with `open_path` (no link in any component);
/// - a regular file with an execute bit, owned by uid 0, not group- or world-writable;
/// - every ancestor up to `/` a directory owned by uid 0, not group- or world-writable.
///
/// No candidate passing gives the last one's `Untrusted { path, why }`. `Unsupported` (no `openat2`) ends the search
/// at once: no candidate could pass.
pub fn trusted_program(candidates: &[&Path]) -> Result<TrustedProgram, FsError> {
    let mut last = (PathBuf::new(), WHY_NO_CANDIDATE);
    for path in candidates {
        match check(path, true, 0) {
            Ok(t) => return Ok(t),
            Err(Why::Unsupported(w)) => return Err(FsError::Unsupported(w)),
            Err(Why::Untrusted(why)) => last = (path.to_path_buf(), why),
        }
    }
    Err(FsError::Untrusted {
        path: last.0,
        why: last.1,
    })
}

/// A file only root can change, with no execute bit asked: the same checks as [`trusted_program`] (an absolute path
/// with no link, a regular file owned by uid 0 and not group- or world-writable, root-owned directories up to `/`).
/// For data bound into a sandbox by path, such as the resolver's file (GL-T7-4).
pub fn root_only_file(path: &Path) -> Result<(), FsError> {
    system_owned_file(path, 0)
}

/// [`root_only_file`] with the owners widened from root to root or a system account: the file and every directory up
/// to `/` are owned by a uid of at most `max_uid` (the system-uid boundary, 999 and below), and none of them is group-
/// or world-writable; the path has no link. For a file a system service makes, such as systemd-resolved's stub
/// `/run/systemd/resolve/stub-resolv.conf` (its directory belongs to `systemd-resolve`), which only that account or
/// root can change.
pub fn system_owned_file(path: &Path, max_uid: u32) -> Result<(), FsError> {
    pin_system_owned_file(path, max_uid).map(drop)
}

/// [`system_owned_file`], keeping what it opened: the file's fd, the one that was checked (its owner and mode read from
/// the fd, the path's directories walked, and the path opened again to be the same file). A caller that binds or reads
/// the fd, never the path again, sees the checked file even if the path is swapped for a link afterwards.
pub fn pin_system_owned_file(path: &Path, max_uid: u32) -> Result<Pinned, FsError> {
    match check_pinned(path, false, max_uid) {
        Ok(p) => Ok(p),
        Err(Why::Unsupported(w)) => Err(FsError::Unsupported(w)),
        Err(Why::Untrusted(why)) => Err(FsError::Untrusted {
            path: path.to_path_buf(),
            why,
        }),
    }
}

/// Why one candidate failed: a refusal, or `Unsupported`, which ends the search (no candidate can pass).
#[derive(Debug, PartialEq, Eq)]
enum Why {
    Untrusted(&'static str),
    Unsupported(&'static str),
}

fn check(path: &Path, need_exec: bool, max_uid: u32) -> Result<TrustedProgram, Why> {
    let pinned = check_pinned(path, need_exec, max_uid)?;
    Ok(TrustedProgram {
        path: path.to_path_buf(),
        dev: pinned.dev,
        ino: pinned.ino,
    })
}

/// [`check`], with the fd it opened.
fn check_pinned(path: &Path, need_exec: bool, max_uid: u32) -> Result<Pinned, Why> {
    // Compared as bytes: `Path`'s own equality ignores `.` components, repeated and trailing slashes.
    let plain = path.components().collect::<PathBuf>();
    if !path.is_absolute()
        || plain.as_os_str() != path.as_os_str()
        || path.components().any(|c| c == Component::ParentDir)
    {
        return Err(Why::Untrusted(WHY_NOT_ABSOLUTE));
    }
    let pinned = open_path(path, Kind::File).map_err(|e| match e {
        FsError::Unsupported(w) => Why::Unsupported(w),
        FsError::Link { .. } => Why::Untrusted(WHY_LINK),
        FsError::NotRegular => Why::Untrusted(WHY_NOT_REGULAR),
        FsError::Io(e) if e.kind() == ErrorKind::NotFound => Why::Untrusted(WHY_NOT_FOUND),
        _ => Why::Untrusted(WHY_CANNOT_OPEN),
    })?;
    let st = fstat(&pinned.fd).map_err(|_| Why::Untrusted(WHY_CANNOT_OPEN))?;
    let mode = Mode::from_raw_mode(st.st_mode);
    if need_exec && !mode.intersects(Mode::XUSR | Mode::XGRP | Mode::XOTH) {
        return Err(Why::Untrusted(WHY_NOT_EXECUTABLE));
    }
    if st.st_uid > max_uid {
        return Err(Why::Untrusted(if max_uid == 0 {
            WHY_NOT_ROOT
        } else {
            WHY_NOT_SYSTEM
        }));
    }
    if mode.intersects(Mode::WGRP | Mode::WOTH) {
        return Err(Why::Untrusted(WHY_WRITABLE));
    }
    ancestors(path, max_uid)?;
    // the directories were read after the file was opened: a path swapped in between would be a different file
    let again = open_path(path, Kind::File).map_err(|_| Why::Untrusted(WHY_CHANGED))?;
    if (again.dev, again.ino) != (pinned.dev, pinned.ino) {
        return Err(Why::Untrusted(WHY_CHANGED));
    }
    Ok(pinned)
}

/// Every ancestor of `path` up to `/`: a directory, owned by a uid of at most `max_uid`, not group- or world-writable.
fn ancestors(path: &Path, max_uid: u32) -> Result<(), Why> {
    for dir in path.ancestors().skip(1) {
        let pinned = open_path(dir, Kind::Dir).map_err(|e| match e {
            FsError::Unsupported(w) => Why::Unsupported(w),
            FsError::Link { .. } => Why::Untrusted(WHY_LINK),
            _ => Why::Untrusted(WHY_CANNOT_OPEN),
        })?;
        let st = fstat(&pinned.fd).map_err(|_| Why::Untrusted(WHY_CANNOT_OPEN))?;
        if st.st_uid > max_uid {
            return Err(Why::Untrusted(if max_uid == 0 {
                WHY_PARENT_NOT_ROOT
            } else {
                WHY_PARENT_NOT_SYSTEM
            }));
        }
        if Mode::from_raw_mode(st.st_mode).intersects(Mode::WGRP | Mode::WOTH) {
            return Err(Why::Untrusted(WHY_PARENT_WRITABLE));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, chown, symlink};

    fn why(r: Result<TrustedProgram, FsError>) -> &'static str {
        match r {
            Err(FsError::Untrusted { why, .. }) => why,
            other => panic!("expected Untrusted, got {}", outcome(&other)),
        }
    }

    /// What a result was, without its paths (a failing test names the case, never prints the value).
    fn outcome(r: &Result<TrustedProgram, FsError>) -> &'static str {
        match r {
            Ok(_) => "a trusted program",
            Err(FsError::Untrusted { .. }) => "Untrusted",
            Err(FsError::Unsupported(_)) => "Unsupported",
            Err(_) => "another error",
        }
    }

    fn uid0(test: &str) -> bool {
        let root = rustix::process::geteuid().is_root();
        if !root {
            // a lane that is meant to run these as root sets the variable: a skip there is a failure, never a pass
            assert!(
                std::env::var_os("DRGNX_REQUIRE_ROOT_TESTS").is_none(),
                "{test}: needs uid 0, and DRGNX_REQUIRE_ROOT_TESTS says this lane runs as root"
            );
            tracing::warn!("{test}: needs uid 0; skipped");
        }
        root
    }

    fn chmod(p: &Path, mode: u32) {
        fs::set_permissions(p, fs::Permissions::from_mode(mode)).unwrap();
    }

    /// `/var/lib/glp-XXXXXX/sub/prog` (0755 each, root's): a fixture that passes, for uid 0 only.
    fn root_owned_fixture() -> (tempfile::TempDir, PathBuf) {
        let top = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/var/lib")
            .unwrap();
        chmod(top.path(), 0o755);
        let sub = top.path().join("sub");
        fs::create_dir(&sub).unwrap();
        chmod(&sub, 0o755);
        let prog = sub.join("prog");
        fs::write(&prog, b"#!/bin/sh\n").unwrap();
        chmod(&prog, 0o755);
        (top, prog)
    }

    /// `/usr/bin/env`'s true name: the file itself on most systems, a link into `/usr/lib/cargo/bin/coreutils/`
    /// where coreutils comes from uutils (Ubuntu 26.04).
    fn system_program() -> PathBuf {
        fs::canonicalize("/usr/bin/env").unwrap()
    }

    #[test]
    fn a_system_program_is_trusted_and_a_link_to_it_is_not() {
        let env = system_program();
        let t = trusted_program(&[&env]).unwrap();
        let m = fs::symlink_metadata(&env).unwrap();
        assert_eq!(
            t,
            TrustedProgram {
                path: env.clone(),
                dev: m.dev(),
                ino: m.ino()
            }
        );
        // Root's own link in root's own directory is still a link: refused, never followed.
        if env != Path::new("/usr/bin/env") {
            assert_eq!(why(trusted_program(&[Path::new("/usr/bin/env")])), WHY_LINK);
        }
    }

    #[test]
    fn the_first_passing_candidate_wins_and_the_last_failure_is_returned() {
        let env = system_program();
        let t = trusted_program(&[Path::new("/nonexistent-glp/env"), &env]).unwrap();
        assert_eq!(t.path, env);
        assert_eq!(why(trusted_program(&[])), WHY_NO_CANDIDATE);
        assert_eq!(
            why(trusted_program(&[Path::new("/nonexistent-glp/env")])),
            WHY_NOT_FOUND
        );
        for bad in [
            "usr/bin/env",
            "/usr/bin/../bin/env",
            "/usr/bin/./env",
            "//usr/bin/env",
            "/usr/bin/env/",
            "",
        ] {
            match trusted_program(&[Path::new("/nonexistent-glp/env"), Path::new(bad)]) {
                Err(FsError::Untrusted { path, why }) => {
                    assert_eq!(
                        (path.as_path(), why),
                        (Path::new(bad), WHY_NOT_ABSOLUTE),
                        "{bad}"
                    );
                }
                other => panic!("{bad}: {}", outcome(&other)),
            }
        }
    }

    #[test]
    fn a_user_owned_file_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        // the true name: on macOS the temp dir is under /var, a link to /private/var (refused as a link first)
        let prog = fs::canonicalize(dir.path()).unwrap().join("prog");
        fs::write(&prog, b"#!/bin/sh\n").unwrap();
        chmod(&prog, 0o755);
        if rustix::process::geteuid().is_root() {
            chown(&prog, Some(65534), Some(65534)).unwrap();
        }
        assert_eq!(why(trusted_program(&[&prog])), WHY_NOT_ROOT);
    }

    #[test]
    fn a_group_writable_parent_is_refused() {
        if !uid0("a_group_writable_parent_is_refused") {
            return;
        }
        let (_top, prog) = root_owned_fixture();
        let sub = prog.parent().unwrap();
        // The control: the fixture passes as made.
        assert_eq!(trusted_program(&[&prog]).unwrap().path, prog);
        chmod(sub, 0o775);
        assert_eq!(why(trusted_program(&[&prog])), WHY_PARENT_WRITABLE);
        chmod(sub, 0o757);
        assert_eq!(why(trusted_program(&[&prog])), WHY_PARENT_WRITABLE);
        chmod(top_of(&prog), 0o775);
        chmod(sub, 0o755);
        assert_eq!(why(trusted_program(&[&prog])), WHY_PARENT_WRITABLE);
    }

    fn top_of(prog: &Path) -> &Path {
        prog.parent().unwrap().parent().unwrap()
    }

    #[test]
    fn a_parent_not_owned_by_root_is_refused() {
        if !uid0("a_parent_not_owned_by_root_is_refused") {
            return;
        }
        let (_top, prog) = root_owned_fixture();
        assert_eq!(trusted_program(&[&prog]).unwrap().path, prog);
        chown(prog.parent().unwrap(), Some(65534), None).unwrap();
        assert_eq!(why(trusted_program(&[&prog])), WHY_PARENT_NOT_ROOT);
    }

    #[test]
    fn a_group_or_world_writable_file_is_refused() {
        if !uid0("a_group_or_world_writable_file_is_refused") {
            return;
        }
        let (_top, prog) = root_owned_fixture();
        assert_eq!(trusted_program(&[&prog]).unwrap().path, prog);
        chmod(&prog, 0o775);
        assert_eq!(why(trusted_program(&[&prog])), WHY_WRITABLE);
        chmod(&prog, 0o757);
        assert_eq!(why(trusted_program(&[&prog])), WHY_WRITABLE);
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    /// Sets `system.posix_acl_access` to: owner rwx, user `uid` rwx, group r-x, mask `mask`, other r-x. False when the
    /// filesystem takes no ACLs (the test is skipped, never passed).
    fn set_acl(p: &Path, uid: u32, mask: u16) -> bool {
        use std::os::unix::ffi::OsStrExt;
        let mut v = 2u32.to_le_bytes().to_vec(); // POSIX_ACL_XATTR_VERSION
        for (tag, perm, id) in [
            (0x01u16, 7u16, u32::MAX), // USER_OBJ
            (0x02, 7, uid),            // USER
            (0x04, 5, u32::MAX),       // GROUP_OBJ
            (0x10, mask, u32::MAX),    // MASK
            (0x20, 5, u32::MAX),       // OTHER
        ] {
            v.extend_from_slice(&tag.to_le_bytes());
            v.extend_from_slice(&perm.to_le_bytes());
            v.extend_from_slice(&id.to_le_bytes());
        }
        let c = std::ffi::CString::new(p.as_os_str().as_bytes()).unwrap();
        let name = c"system.posix_acl_access";
        // SAFETY: valid NUL-terminated strings and a buffer of the stated length.
        unsafe { libc::setxattr(c.as_ptr(), name.as_ptr(), v.as_ptr().cast(), v.len(), 0) == 0 }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    #[test]
    fn a_file_or_parent_whose_acl_grants_write_is_refused() {
        if !uid0("a_file_or_parent_whose_acl_grants_write_is_refused") {
            return;
        }
        let (_top, prog) = root_owned_fixture();
        assert_eq!(trusted_program(&[&prog]).unwrap().path, prog);
        // GL-T1-4: a named-user ACL entry with write raises the mask, and the mask is the file's group bits, so the
        // mode check sees it. An ACL that only reads or executes (mask r-x) stays trusted.
        if !set_acl(&prog, 65534, 0o7) {
            tracing::warn!(
                "a_file_or_parent_whose_acl_grants_write_is_refused: no ACLs here; skipped"
            );
            return;
        }
        assert_eq!(why(trusted_program(&[&prog])), WHY_WRITABLE);
        assert!(set_acl(&prog, 65534, 0o5));
        assert_eq!(trusted_program(&[&prog]).unwrap().path, prog);
        let sub = prog.parent().unwrap();
        assert!(set_acl(sub, 65534, 0o7));
        assert_eq!(why(trusted_program(&[&prog])), WHY_PARENT_WRITABLE);
    }

    #[test]
    fn root_only_file_needs_no_execute_bit_but_the_same_ownership() {
        if !uid0("root_only_file_needs_no_execute_bit_but_the_same_ownership") {
            return;
        }
        let (_top, prog) = root_owned_fixture();
        chmod(&prog, 0o644);
        root_only_file(&prog).unwrap();
        chmod(&prog, 0o664);
        assert!(matches!(
            root_only_file(&prog),
            Err(FsError::Untrusted {
                why: WHY_WRITABLE,
                ..
            })
        ));
        chmod(&prog, 0o644);
        chown(prog.parent().unwrap(), Some(65534), None).unwrap();
        assert!(matches!(
            root_only_file(&prog),
            Err(FsError::Untrusted {
                why: WHY_PARENT_NOT_ROOT,
                ..
            })
        ));
    }

    #[test]
    fn a_file_without_an_execute_bit_is_refused() {
        if !uid0("a_file_without_an_execute_bit_is_refused") {
            return;
        }
        let (_top, prog) = root_owned_fixture();
        assert_eq!(trusted_program(&[&prog]).unwrap().path, prog);
        chmod(&prog, 0o644);
        assert_eq!(why(trusted_program(&[&prog])), WHY_NOT_EXECUTABLE);
        chmod(&prog, 0o744);
        assert_eq!(trusted_program(&[&prog]).unwrap().path, prog);
    }

    #[test]
    fn a_directory_or_a_link_is_refused() {
        if !uid0("a_directory_or_a_link_is_refused") {
            return;
        }
        let (_top, prog) = root_owned_fixture();
        let sub = prog.parent().unwrap();
        fs::create_dir(sub.join("dir")).unwrap();
        chmod(&sub.join("dir"), 0o755);
        assert_eq!(why(trusted_program(&[&sub.join("dir")])), WHY_NOT_REGULAR);
        symlink(&prog, sub.join("link")).unwrap();
        assert_eq!(why(trusted_program(&[&sub.join("link")])), WHY_LINK);
    }

    #[test]
    fn tmp_is_never_a_trusted_parent() {
        // macOS: /tmp is a link to /private/tmp (refused as a link); the directory itself is /private/tmp.
        let tmp = Path::new(if cfg!(target_os = "macos") {
            "/private/tmp"
        } else {
            "/tmp"
        });
        assert_eq!(
            ancestors(&tmp.join("prog"), 0).unwrap_err(),
            Why::Untrusted(WHY_PARENT_WRITABLE)
        );
        if !uid0("tmp_is_never_a_trusted_parent (the whole candidate)") {
            return;
        }
        // Root's own 0755 program in root's own 0700 directory under /tmp.
        let dir = tempfile::Builder::new()
            .prefix("glp-")
            .tempdir_in("/tmp")
            .unwrap();
        let prog = dir.path().join("prog");
        fs::write(&prog, b"#!/bin/sh\n").unwrap();
        chmod(&prog, 0o755);
        assert_eq!(why(trusted_program(&[&prog])), WHY_PARENT_WRITABLE);
    }

    #[test]
    fn ancestors_of_a_system_program_pass() {
        ancestors(Path::new("/usr/bin/env"), 0).unwrap();
    }

    fn why_of(r: Result<(), FsError>) -> &'static str {
        match r {
            Err(FsError::Untrusted { why, .. }) => why,
            Ok(()) => panic!("expected Untrusted, got Ok"),
            Err(_) => panic!("expected Untrusted, got another error"),
        }
    }

    /// The fixture's directories and file made over to a system account (uid 100): systemd-resolved's own shape.
    fn system_owned_fixture() -> (tempfile::TempDir, PathBuf) {
        let (top, prog) = root_owned_fixture();
        let sub = prog.parent().unwrap().to_path_buf();
        for p in [top.path(), sub.as_path(), prog.as_path()] {
            chown(p, Some(100), None).unwrap();
        }
        chmod(&prog, 0o644);
        (top, prog)
    }

    /// systemd-resolved's stub: a file and its directories owned by a system account, not writable by anyone else.
    /// `root_only_file` refuses it; `system_owned_file` takes it up to the system-uid boundary only.
    #[test]
    fn a_chain_of_system_owners_is_trusted_as_a_system_file_only() {
        if !uid0("a_chain_of_system_owners_is_trusted_as_a_system_file_only") {
            return;
        }
        let (_top, prog) = system_owned_fixture();
        system_owned_file(&prog, 999).unwrap();
        system_owned_file(&prog, 100).unwrap();
        assert_eq!(why_of(system_owned_file(&prog, 99)), WHY_NOT_SYSTEM);
        assert_eq!(why_of(root_only_file(&prog)), WHY_NOT_ROOT);
        // the owners may be mixed: root's file under a system account's directory
        chown(&prog, Some(0), None).unwrap();
        system_owned_file(&prog, 999).unwrap();
        assert_eq!(why_of(root_only_file(&prog)), WHY_PARENT_NOT_ROOT);
    }

    #[test]
    fn a_user_owner_or_a_writable_directory_is_still_refused_as_a_system_file() {
        if !uid0("a_user_owner_or_a_writable_directory_is_still_refused_as_a_system_file") {
            return;
        }
        let (_top, prog) = system_owned_fixture();
        let sub = prog.parent().unwrap().to_path_buf();
        // a login user's file (uid 1000, the first past the boundary) and nobody (65534)
        for uid in [1000u32, 65534] {
            chown(&prog, Some(uid), None).unwrap();
            assert_eq!(
                why_of(system_owned_file(&prog, 999)),
                WHY_NOT_SYSTEM,
                "{uid}"
            );
        }
        chown(&prog, Some(100), None).unwrap();
        // ... or a login user's directory above it
        chown(&sub, Some(1000), None).unwrap();
        assert_eq!(why_of(system_owned_file(&prog, 999)), WHY_PARENT_NOT_SYSTEM);
        chown(&sub, Some(100), None).unwrap();
        // group- or world-writable: the file, then the directory
        for mode in [0o664, 0o646] {
            chmod(&prog, mode);
            assert_eq!(
                why_of(system_owned_file(&prog, 999)),
                WHY_WRITABLE,
                "{mode:o}"
            );
        }
        chmod(&prog, 0o644);
        for mode in [0o775, 0o757] {
            chmod(&sub, mode);
            assert_eq!(
                why_of(system_owned_file(&prog, 999)),
                WHY_PARENT_WRITABLE,
                "{mode:o}"
            );
        }
        chmod(&sub, 0o755);
        system_owned_file(&prog, 999).unwrap();
    }

    #[test]
    fn a_link_in_a_system_files_path_is_refused() {
        if !uid0("a_link_in_a_system_files_path_is_refused") {
            return;
        }
        let (top, prog) = system_owned_fixture();
        let link = top.path().join("link");
        symlink(prog.parent().unwrap(), &link).unwrap();
        assert_eq!(why_of(system_owned_file(&link.join("prog"), 999)), WHY_LINK);
        let file_link = top.path().join("file-link");
        symlink(&prog, &file_link).unwrap();
        assert_eq!(why_of(system_owned_file(&file_link, 999)), WHY_LINK);
    }

    /// The fd a pin returns is the file that was checked: the path swapped for a link to another file afterwards does
    /// not change what the fd is (a caller binds the fd, not the path).
    #[test]
    fn a_pinned_file_stays_the_checked_one_when_its_path_is_swapped() {
        if !uid0("a_pinned_file_stays_the_checked_one_when_its_path_is_swapped") {
            return;
        }
        let (_top, prog) = system_owned_fixture();
        let pinned = pin_system_owned_file(&prog, 999).unwrap();
        let original = (pinned.dev, pinned.ino);
        let other = prog.parent().unwrap().join("shadow");
        fs::write(&other, b"secret\n").unwrap();
        fs::remove_file(&prog).unwrap();
        symlink(&other, &prog).unwrap();
        let st = rustix::fs::fstat(&pinned.fd).unwrap();
        assert_eq!((st.st_dev as u64, st.st_ino as u64), original);
        assert_ne!(original.1, fs::metadata(&other).unwrap().ino());
        // and the path, now a link, is refused if checked again
        assert_eq!(why_of(system_owned_file(&prog, 999)), WHY_LINK);
    }
}
