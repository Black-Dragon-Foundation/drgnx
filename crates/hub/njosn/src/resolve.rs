//! Live path resolution: the canonical path of a call's argument in the task's own view, with each symbolic link on the
//! way as an entry of its own (review M2). Done while the task waits for the answer, against `/proc/<tid>/root`, so an
//! absolute link resolves as the task resolves it. A missing last component gives an absent entry of its own path; a
//! link loop, a path that cannot be taken apart or a relative path with no base give `Loss(UnreadPath)`.
//!
//! One syscall `openat2(RESOLVE_IN_ROOT | RESOLVE_NO_MAGICLINKS)` answers the common case (no link on the way). When
//! its canonical path differs from the asked path, or the path is missing, a walk by components finds each link.

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::os::fd::{AsFd, AsRawFd, BorrowedFd};
use std::os::unix::ffi::OsStringExt;
use std::path::{Component, Path, PathBuf};

use forseti::recorded::LossReason;
use rustix::fs::{AtFlags, FileType, Mode, OFlags, ResolveFlags};
use saman::Blocking;

use crate::event::Resolved;

/// The most links one path may pass through (the kernel's limit is 40).
const LINKS_MAX: u32 = 40;

/// `path` resolved in the view of task `tid` (its root and, for a relative path, `base`).
pub fn resolve(
    b: &Blocking,
    tid: u32,
    base: Option<&Path>,
    path: &Path,
) -> Result<Vec<Resolved>, LossReason> {
    let root = open_root(b, tid).map_err(|_| LossReason::PidInvisible)?;
    resolve_in(b, root.as_fd(), base, path)
}

/// An `O_PATH` descriptor of the root of task `tid`, to resolve many paths against.
pub fn open_root(_b: &Blocking, tid: u32) -> std::io::Result<std::os::fd::OwnedFd> {
    rustix::fs::open(
        format!("/proc/{tid}/root"),
        OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )
    .map_err(std::io::Error::from)
}

/// `path` resolved against the root directory `root`.
pub fn resolve_in(
    b: &Blocking,
    root: BorrowedFd<'_>,
    base: Option<&Path>,
    path: &Path,
) -> Result<Vec<Resolved>, LossReason> {
    let full = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.ok_or(LossReason::UnreadPath)?.join(path)
    };
    if !full.is_absolute() || through_magic_link(&full) {
        return Err(LossReason::UnreadPath);
    }
    if starts_in_kernel(&full) {
        // design 5.4: `/proc`, `/sys` and `/dev` are not inputs, so they are not walked (the helper is outside the
        // task's pid namespace, where `readlink /proc/self` fails). A link of the tree that leads there is walked up to it.
        return Ok(vec![Resolved {
            path: lexical(&full),
            link: false,
            exists: true,
            dir: false,
        }]);
    }
    if is_plain(&full)
        && let Some(r) = fast(b, root, &full)
    {
        return Ok(vec![r]);
    }
    walk(b, root, &full)
}

/// Whether PATH goes on through a magic link of `/proc` or `/dev/fd`: `cwd`, `root` or a descriptor of a process, or a
/// standard descriptor, with something after it. The helper is not in the task's pid namespace, so `proc/self` is not
/// the task there, and the link's target cannot be found. The link itself (the last component) is no such path.
pub(crate) fn through_magic_link(path: &Path) -> bool {
    let parts: Vec<&str> = path
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => n.to_str(),
            _ => None,
        })
        .collect();
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match parts.as_slice() {
        ["proc", who, rest @ ..] if *who == "self" || *who == "thread-self" || digits(who) => {
            magic_in_proc(rest)
        }
        ["dev", "fd", n, _, ..] => digits(n),
        ["dev", "stdin" | "stdout" | "stderr", _, ..] => true,
        _ => false,
    }
}

/// The part of a `/proc/PID/...` path after the process: through `cwd`, `root` or `fd/N`, with more after it.
fn magic_in_proc(rest: &[&str]) -> bool {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    match rest {
        ["cwd" | "root", _, ..] => true,
        ["fd", n, _, ..] => digits(n),
        ["task", tid, more @ ..] if digits(tid) => magic_in_proc(more),
        _ => false,
    }
}

/// Whether the first component of PATH (absolute) is `proc`, `sys` or `dev`.
fn starts_in_kernel(path: &Path) -> bool {
    matches!(
        path.components().nth(1),
        Some(Component::Normal(n)) if n == "proc" || n == "sys" || n == "dev"
    )
}

/// PATH without its `.` and `..` components (`..` takes the component before it).
fn lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::from("/");
    for c in path.components() {
        match c {
            Component::Normal(n) => out.push(n),
            Component::ParentDir => {
                out.pop();
            }
            _ => {}
        }
    }
    out
}

/// Absolute, with normal components only: no `.`, no `..`.
fn is_plain(p: &Path) -> bool {
    p.components()
        .all(|c| matches!(c, Component::RootDir | Component::Normal(_)))
}

fn rel(p: &Path) -> &Path {
    p.strip_prefix("/")
        .ok()
        .filter(|r| !r.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."))
}

/// One `openat2`: the canonical path equals the asked path, so no link was on the way.
fn fast(_b: &Blocking, root: BorrowedFd<'_>, full: &Path) -> Option<Resolved> {
    let fd = rustix::fs::openat2(
        root,
        rel(full),
        OFlags::PATH | OFlags::CLOEXEC,
        Mode::empty(),
        ResolveFlags::IN_ROOT | ResolveFlags::NO_MAGICLINKS,
    )
    .ok()?;
    let link = rustix::fs::readlinkat(
        rustix::fs::CWD,
        format!("/proc/self/fd/{}", fd.as_raw_fd()),
        Vec::new(),
    )
    .ok()?;
    let canon = PathBuf::from(OsString::from_vec(link.into_bytes()));
    if canon != full {
        return None;
    }
    let st = rustix::fs::fstat(&fd).ok()?;
    let ft = FileType::from_raw_mode(st.st_mode);
    // an O_PATH descriptor of a link would be the link itself: the walk records it
    (ft != FileType::Symlink).then_some(Resolved {
        path: canon,
        link: false,
        exists: true,
        dir: ft == FileType::Directory,
    })
}

fn join(parts: &[OsString]) -> PathBuf {
    let mut p = PathBuf::from("/");
    for c in parts {
        p.push(c);
    }
    p
}

/// The walk by components: each link is followed by its text, in the task's root.
fn walk(_b: &Blocking, root: BorrowedFd<'_>, full: &Path) -> Result<Vec<Resolved>, LossReason> {
    let mut cur: Vec<OsString> = Vec::new();
    let mut todo: VecDeque<OsString> = full
        .components()
        .filter_map(|c| match c {
            Component::Normal(n) => Some(n.to_os_string()),
            Component::ParentDir => Some(OsString::from("..")),
            _ => None,
        })
        .collect();
    let mut out = Vec::new();
    let mut links = 0;
    let mut last_dir = true; // the root
    while let Some(name) = todo.pop_front() {
        if name == OsStr::new("..") {
            cur.pop();
            last_dir = true;
            continue;
        }
        let mut cand = cur.clone();
        cand.push(name.clone());
        let cand_path = join(&cand);
        match rustix::fs::statat(root, rel(&cand_path), AtFlags::SYMLINK_NOFOLLOW) {
            Ok(st) => {
                let ft = FileType::from_raw_mode(st.st_mode);
                if ft == FileType::Symlink {
                    links += 1;
                    if links > LINKS_MAX {
                        return Err(LossReason::UnreadPath);
                    }
                    let target = rustix::fs::readlinkat(root, rel(&cand_path), Vec::new())
                        .map_err(|_| LossReason::UnreadPath)?;
                    let target = PathBuf::from(OsString::from_vec(target.into_bytes()));
                    out.push(Resolved {
                        path: cand_path,
                        link: true,
                        exists: true,
                        dir: false,
                    });
                    if target.is_absolute() {
                        cur.clear();
                    }
                    let mut parts: Vec<OsString> = target
                        .components()
                        .filter_map(|c| match c {
                            Component::Normal(n) => Some(n.to_os_string()),
                            Component::ParentDir => Some(OsString::from("..")),
                            _ => None,
                        })
                        .collect();
                    while let Some(p) = parts.pop() {
                        todo.push_front(p);
                    }
                } else {
                    cur = cand;
                    last_dir = ft == FileType::Directory;
                }
            }
            Err(e) if is_absent(e) => {
                // the rest of the path is absent now: its lexical form, under the canonical directory so far
                let mut path = cand_path;
                let mut rest: Vec<OsString> = Vec::new();
                for c in todo {
                    if c == OsStr::new("..") {
                        rest.pop();
                    } else {
                        rest.push(c);
                    }
                }
                for c in rest {
                    path.push(c);
                }
                out.push(Resolved {
                    path,
                    link: false,
                    exists: false,
                    dir: false,
                });
                return Ok(out);
            }
            Err(_) => return Err(LossReason::UnreadPath),
        }
    }
    out.push(Resolved {
        path: join(&cur),
        link: false,
        exists: true,
        dir: last_dir,
    });
    Ok(out)
}

/// A missing path: absent for the task. A folder that may not be searched is not absent (audit L2): the rest of the
/// path would be joined as text and a link after that point would not be followed; it is a loss.
fn is_absent(e: rustix::io::Errno) -> bool {
    matches!(e, rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::fd::AsFd;

    /// `super::resolve_in` with a token of its own (the local name shadows the glob import).
    fn resolve_in(
        root: BorrowedFd<'_>,
        base: Option<&Path>,
        path: &Path,
    ) -> Result<Vec<Resolved>, LossReason> {
        saman::entry(|b| super::resolve_in(b, root, base, path)).unwrap()
    }

    fn dir_fd(p: &Path) -> std::os::fd::OwnedFd {
        rustix::fs::open(
            p,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )
        .unwrap()
    }

    /// A temp tree: `a/b/file`, `a/dirlink -> b`, `a/abs -> /a/b/file`, `loop1 -> loop2`, `loop2 -> loop1`.
    fn tree() -> (tempfile::TempDir, PathBuf) {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, t.path()).unwrap();
            eitri::fs::create_dir_all(b, root.join("a/b")).unwrap();
            eitri::replace_file(b, &root.join("a/b/file"), b"x").unwrap();
            eitri::fs::symlink(b, "b", root.join("a/dirlink")).unwrap();
            eitri::fs::symlink(b, "/a/b/file", root.join("a/abs")).unwrap();
            eitri::fs::symlink(b, "loop2", root.join("loop1")).unwrap();
            eitri::fs::symlink(b, "loop1", root.join("loop2")).unwrap();
            (t, root)
        })
        .unwrap()
    }

    fn paths(r: &[Resolved]) -> Vec<(String, bool, bool, bool)> {
        r.iter()
            .map(|x| (x.path.display().to_string(), x.link, x.exists, x.dir))
            .collect()
    }

    #[test]
    fn a_plain_path_is_one_entry_and_a_directory_says_so() {
        let (_t, root) = tree();
        let fd = dir_fd(&root);
        let r = resolve_in(fd.as_fd(), None, Path::new("/a/b/file")).unwrap();
        assert_eq!(paths(&r), vec![("/a/b/file".into(), false, true, false)]);
        let r = resolve_in(fd.as_fd(), None, Path::new("/a/b")).unwrap();
        assert_eq!(paths(&r), vec![("/a/b".into(), false, true, true)]);
        let r = resolve_in(fd.as_fd(), None, Path::new("/")).unwrap();
        assert_eq!(paths(&r), vec![("/".into(), false, true, true)]);
    }

    /// The root is the task's root: `/a` is `ROOT/a` here, and an absolute link stays inside it.
    #[test]
    fn a_link_on_the_way_is_an_entry_and_an_absolute_link_stays_in_the_root() {
        let (_t, root) = tree();
        let fd = dir_fd(&root);
        let r = resolve_in(fd.as_fd(), None, Path::new("/a/dirlink/file")).unwrap();
        assert_eq!(
            paths(&r),
            vec![
                ("/a/dirlink".into(), true, true, false),
                ("/a/b/file".into(), false, true, false)
            ]
        );
        let r = resolve_in(fd.as_fd(), None, Path::new("/a/abs")).unwrap();
        assert_eq!(
            paths(&r),
            vec![
                ("/a/abs".into(), true, true, false),
                ("/a/b/file".into(), false, true, false)
            ]
        );
    }

    #[test]
    fn dots_and_a_relative_path_resolve_against_the_base() {
        let (_t, root) = tree();
        let fd = dir_fd(&root);
        let r = resolve_in(
            fd.as_fd(),
            Some(Path::new("/a/b")),
            Path::new("../b/./file"),
        )
        .unwrap();
        assert_eq!(paths(&r), vec![("/a/b/file".into(), false, true, false)]);
        let r = resolve_in(fd.as_fd(), None, Path::new("/a/b/../../../a/b")).unwrap();
        assert_eq!(paths(&r), vec![("/a/b".into(), false, true, true)]);
        assert_eq!(
            resolve_in(fd.as_fd(), None, Path::new("relative")),
            Err(LossReason::UnreadPath)
        );
    }

    #[test]
    fn a_missing_last_component_is_absent_under_its_parent() {
        let (_t, root) = tree();
        let fd = dir_fd(&root);
        let r = resolve_in(fd.as_fd(), None, Path::new("/a/dirlink/new/x")).unwrap();
        assert_eq!(
            paths(&r),
            vec![
                ("/a/dirlink".into(), true, true, false),
                ("/a/b/new/x".into(), false, false, false)
            ]
        );
        let r = resolve_in(fd.as_fd(), None, Path::new("/a/b/file/below")).unwrap();
        assert_eq!(
            paths(&r),
            vec![("/a/b/file/below".into(), false, false, false)]
        );
    }

    /// F7: a path that goes on through `cwd`, `root` or a descriptor of `/proc/self` (or `/dev/fd`) cannot be resolved by
    /// the helper (it is not in the task's pid namespace): a typed loss. The magic link itself (`/proc/self/exe`,
    /// `/proc/self/fd/3`, the listing of `/proc/self/fd`) goes on as before.
    #[test]
    fn a_path_through_a_proc_magic_link_is_unread() {
        for p in [
            "/proc/self/cwd/x",
            "/proc/self/root/work/x",
            "/proc/self/fd/3/x",
            "/proc/thread-self/cwd/a/b",
            "/proc/1234/cwd/x",
            "/proc/self/task/77/root/x",
            "/dev/fd/4/x",
            "/dev/stdin/x",
        ] {
            assert!(through_magic_link(Path::new(p)), "{p}");
        }
        for p in [
            "/proc/self/exe",
            "/proc/self/cwd",
            "/proc/self/fd",
            "/proc/self/fd/3",
            "/proc/self/status",
            "/proc/cpuinfo",
            "/dev/null",
            "/dev/fd",
            "/work/proc/self/cwd/x",
        ] {
            assert!(!through_magic_link(Path::new(p)), "{p}");
        }
        let (_t, root) = tree();
        let fd = dir_fd(&root);
        assert_eq!(
            resolve_in(fd.as_fd(), None, Path::new("/proc/self/cwd/x")),
            Err(LossReason::UnreadPath)
        );
    }

    /// L2 (also as a superuser, who searches every folder): refusing to look is not absence.
    #[test]
    fn permission_denied_is_not_absent() {
        assert!(!is_absent(rustix::io::Errno::ACCESS));
        assert!(is_absent(rustix::io::Errno::NOENT));
        assert!(is_absent(rustix::io::Errno::NOTDIR));
    }

    /// L2: a folder that the helper may not search is a loss, not an absent path: the rest of the path would be joined as
    /// text and a link after that point would not be followed.
    #[test]
    fn an_unsearchable_folder_is_a_loss_not_absent() {
        use std::os::unix::fs::PermissionsExt;
        // a superuser searches every folder
        if rustix::process::geteuid().is_root() {
            return;
        }
        let (_t, root) = tree();
        saman::entry(|b| {
            eitri::fs::create_dir_all(b, root.join("locked/inner")).unwrap();
            eitri::fs::set_permissions(
                b,
                root.join("locked"),
                std::fs::Permissions::from_mode(0o000),
            )
            .unwrap();
        })
        .unwrap();
        let fd = dir_fd(&root);
        let r = resolve_in(fd.as_fd(), None, Path::new("/locked/inner/file"));
        saman::entry(|b| {
            eitri::fs::set_permissions(
                b,
                root.join("locked"),
                std::fs::Permissions::from_mode(0o755),
            )
            .unwrap();
        })
        .unwrap();
        assert_eq!(r, Err(LossReason::UnreadPath));
    }

    /// Design 5.4: `/proc`, `/sys` and `/dev` are not inputs, so they are not walked. In a container the helper is not in
    /// the task's pid namespace, and `readlink /proc/self` fails there: a walk of `/proc/self/exe`, `/proc/mounts` or
    /// `/dev/fd` gave a loss. Here `proc/self` is a link that never ends, as that failure is for the walk.
    #[test]
    fn a_path_under_proc_sys_or_dev_is_not_walked() {
        let (_t, root) = tree();
        saman::entry(|b| {
            for d in ["proc", "dev", "sys"] {
                eitri::fs::create_dir_all(b, root.join(d)).unwrap();
            }
            eitri::fs::symlink(b, "self", root.join("proc/self")).unwrap();
            eitri::fs::symlink(b, "self/mounts", root.join("proc/mounts")).unwrap();
            eitri::fs::symlink(b, "/proc/self/fd", root.join("dev/fd")).unwrap();
        })
        .unwrap();
        let fd = dir_fd(&root);
        for p in [
            "/proc/self/exe",
            "/proc/self/cgroup",
            "/proc/mounts",
            "/dev/fd",
            "/dev/fd/3",
            "/sys/fs/cgroup",
        ] {
            let r = resolve_in(fd.as_fd(), None, Path::new(p));
            assert_eq!(
                r.map(|v| v.last().map(|x| x.path.display().to_string())),
                Ok(Some(p.into())),
                "{p}"
            );
        }
        // through a descriptor link the target is unknown: still a typed loss
        assert_eq!(
            resolve_in(fd.as_fd(), None, Path::new("/proc/self/fd/3/x")),
            Err(LossReason::UnreadPath)
        );
    }

    /// Only a path that STARTS at `/proc`, `/sys` or `/dev` (after the lexical join) is not walked. A link of the tree
    /// that leads there is walked up to that point, and past it.
    #[test]
    fn a_tree_link_into_proc_is_still_walked() {
        let (_t, root) = tree();
        saman::entry(|b| {
            eitri::fs::create_dir_all(b, root.join("proc")).unwrap();
            eitri::replace_file(b, &root.join("proc/version"), b"v").unwrap();
            eitri::fs::symlink(b, "/proc", root.join("lnk")).unwrap();
        })
        .unwrap();
        let fd = dir_fd(&root);
        let r = resolve_in(fd.as_fd(), None, Path::new("/lnk/version")).unwrap();
        assert_eq!(
            paths(&r),
            vec![
                ("/lnk".into(), true, true, false),
                ("/proc/version".into(), false, true, false)
            ]
        );
    }

    /// Review Focus 3: a loop is a typed loss, never a hang.
    #[test]
    fn a_symlink_loop_is_unread_path() {
        let (_t, root) = tree();
        let fd = dir_fd(&root);
        assert_eq!(
            resolve_in(fd.as_fd(), None, Path::new("/loop1")),
            Err(LossReason::UnreadPath)
        );
    }
}
