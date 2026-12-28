//! Trees: the one walk that sizes a folder and the one removal that empties it (runner disk spec §12). Every cleanup
//! of drgnx sizes and removes through these two, so none follows a link or leaves its root.
//!
//! - [`tree_blocks`]: the blocks a tree holds (`st_blocks × 512`, so a sparse file counts what it uses), no link
//!   followed and a link counted as a link; a caller's stop (a time budget) ends it early, marked incomplete.
//! - [`remove_tree`]: `root/rel` removed whole, each folder on the way opened with `O_NOFOLLOW`; below it nothing is
//!   followed (a link is removed as a link) and a read-only folder is made writable by its owner to be emptied.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::io;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};

use crate::Links;

use rustix::fs::{
    AtFlags, Dir, FileType, Mode, OFlags, Stat, fchmod, open, openat, statat, unlinkat,
};

/// The size of a tree, bytes, and whether the walk saw all of it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct TreeSize {
    pub bytes: u64,
    /// False when OUT_OF_TIME stopped the walk: `bytes` is then what it saw.
    pub complete: bool,
}

/// The files with more than one name that a caller counted already: a file is counted under one of its names, in one of the
/// trees that hold one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FilesSeen(HashSet<(u64, u64)>);

impl FilesSeen {
    /// Whether the file of ST was not counted yet; it is from now on.
    pub(crate) fn first(&mut self, st: &Stat) -> bool {
        st.st_nlink < 2 || self.0.insert((st.st_dev as _, st.st_ino as _))
    }

    /// The files of OTHER are counted too.
    pub fn extend(&mut self, other: &FilesSeen) {
        self.0.extend(&other.0);
    }
}

/// The blocks the tree at ROOT holds, in bytes (`st_blocks × 512`). No link is followed: a link counts its own blocks.
/// OUT_OF_TIME is asked between entries; once it says so the walk stops, incomplete. A ROOT that is gone is 0, complete.
pub fn tree_blocks(root: &Path, out_of_time: &dyn Fn() -> bool) -> io::Result<TreeSize> {
    walk_root(root, out_of_time, &mut |_| true)
}

/// [`tree_blocks`] that counts a regular file only when its link count is in LINKS: another owner of the file counts it
/// (the runner's content store counts each byte once, at the holder that its removal frees).
pub fn tree_blocks_links(
    root: &Path,
    out_of_time: &dyn Fn() -> bool,
    links: Links,
) -> io::Result<TreeSize> {
    walk_root(root, out_of_time, &mut |st| named(st, links))
}

/// [`tree_blocks`] that counts each file once: one that SEEN has is left out, and SEEN has every file of the tree after it.
pub fn tree_blocks_once(
    root: &Path,
    out_of_time: &dyn Fn() -> bool,
    seen: &mut FilesSeen,
) -> io::Result<TreeSize> {
    walk_root(root, out_of_time, &mut |st| seen.first(st))
}

/// The walk of every form: COUNTS says of each regular file whether its blocks count.
fn walk_root(
    root: &Path,
    out_of_time: &dyn Fn() -> bool,
    counts: &mut dyn FnMut(&Stat) -> bool,
) -> io::Result<TreeSize> {
    let st = match rustix::fs::lstat(root) {
        Ok(st) => st,
        Err(e) if e == rustix::io::Errno::NOENT => {
            return Ok(TreeSize {
                bytes: 0,
                complete: true,
            });
        }
        Err(e) => return Err(e.into()),
    };
    let mut size = TreeSize {
        bytes: counted(&st, counts),
        complete: true,
    };
    if FileType::from_raw_mode(st.st_mode as _) == FileType::Directory {
        let dir = open(root, DIR_NOFOLLOW, Mode::empty())?;
        walk(&dir, out_of_time, counts, &mut size)?;
    }
    Ok(size)
}

/// The bytes a stat's blocks take.
pub(crate) fn blocks(st: &Stat) -> u64 {
    (st.st_blocks as u64).saturating_mul(512)
}

/// Whether the link count of ST is in LINKS.
fn named(st: &Stat, links: Links) -> bool {
    // `st_nlink` is a `u64` on x86-64 and a `u32` on arm64: the limits are converted to its type (`as _`)
    let n = st.st_nlink;
    match links {
        Links::UpTo(max) => n <= max as _,
        // `cmp` and not `!=`: `!=` leaves the type of `as _` open where `st_nlink` is a `u16` (macOS)
        Links::Except(not) => n.cmp(&(not as _)).is_ne(),
    }
}

/// The bytes ST adds to a walk: none for a regular file that COUNTS leaves out.
fn counted(st: &Stat, counts: &mut dyn FnMut(&Stat) -> bool) -> u64 {
    let regular = FileType::from_raw_mode(st.st_mode as _) == FileType::RegularFile;
    if regular && !counts(st) {
        0
    } else {
        blocks(st)
    }
}

/// Adds the blocks of everything under DIR to SIZE, until OUT_OF_TIME says stop. An entry that went meanwhile counts
/// nothing; a folder that cannot be opened counts its own blocks only.
fn walk(
    dir: &OwnedFd,
    out_of_time: &dyn Fn() -> bool,
    counts: &mut dyn FnMut(&Stat) -> bool,
    size: &mut TreeSize,
) -> io::Result<()> {
    for n in entries(dir)? {
        if out_of_time() {
            size.complete = false;
            return Ok(());
        }
        let Ok(st) = statat(dir, &n, AtFlags::SYMLINK_NOFOLLOW) else {
            continue;
        };
        size.bytes = size.bytes.saturating_add(counted(&st, counts));
        if FileType::from_raw_mode(st.st_mode as _) == FileType::Directory
            && let Ok(sub) = openat(dir, &n, DIR_NOFOLLOW, Mode::empty())
        {
            walk(&sub, out_of_time, counts, size)?;
            if !size.complete {
                return Ok(());
            }
        }
    }
    Ok(())
}

/// Removes `root/rel` whole. REL is a plain relative path (no `..`, no root); each folder on the way is opened with
/// `O_NOFOLLOW` (a link there fails the removal), and below it nothing is followed: a link is removed as a link.
pub fn remove_tree(root: &Path, rel: &Path) -> io::Result<()> {
    remove_tree_slice(root, rel, u64::MAX).map(|_| ())
}

/// The folder that holds REL's last name (each folder on the way opened without following a link), and that name.
fn parent_of<'a>(root: &Path, rel: &'a Path) -> io::Result<(OwnedFd, &'a OsStr)> {
    let names = rel
        .components()
        .map(|c| match c {
            Component::Normal(n) => Ok(n),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("{}: not a plain relative path", rel.display()),
            )),
        })
        .collect::<io::Result<Vec<&OsStr>>>()?;
    let Some((last, parents)) = names.split_last() else {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "an empty path"));
    };
    let mut dir = open(
        root,
        OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    for n in parents {
        dir = openat(&dir, *n, DIR_NOFOLLOW, Mode::empty())?;
    }
    Ok((dir, last))
}

/// What one call of [`remove_tree_slice`] did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Slice {
    /// The bytes it freed (`st_blocks × 512` of each entry it removed; a file counts when its last name goes).
    pub bytes: u64,
    /// True when the whole tree, `rel` itself too, is gone; false when more is left for the next call.
    pub done: bool,
}

/// The bytes of a slice that stand for one entry: the removal of a name costs the disk about one block, also when it frees none.
const ENTRY_BYTES: u64 = 4096;

/// [`remove_tree`] in a slice: removes entries of `root/rel` until MAX_BYTES are freed, or until one entry for each 4 KiB of
/// MAX_BYTES is gone (a tree of files that have other names frees nothing), then returns with `done` false. A slice ends after
/// the entry that passes its bound. The next call goes on with what is left. A caller that waits between the calls (the disk
/// guard, for the disk's IO pressure) is never held by one big tree. The same rules as [`remove_tree`]: no link is followed, a
/// read-only folder is made writable by its owner.
pub fn remove_tree_slice(root: &Path, rel: &Path, max_bytes: u64) -> io::Result<Slice> {
    let (dir, last) = parent_of(root, rel)?;
    let mut cut = Cut {
        bytes: 0,
        entries: 0,
        max_bytes,
        max_entries: (max_bytes / ENTRY_BYTES).max(1),
    };
    let done = remove_at(&dir, last, &mut cut)?;
    Ok(Slice {
        bytes: cut.bytes,
        done,
    })
}

/// What a slice did so far, and its bounds.
struct Cut {
    bytes: u64,
    entries: u64,
    max_bytes: u64,
    max_entries: u64,
}

impl Cut {
    /// One more entry is gone, and with it BYTES.
    fn removed(&mut self, bytes: u64) {
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries += 1;
    }

    fn full(&self) -> bool {
        self.bytes >= self.max_bytes || self.entries >= self.max_entries
    }
}

pub(crate) const DIR_NOFOLLOW: OFlags = OFlags::RDONLY
    .union(OFlags::DIRECTORY)
    .union(OFlags::NOFOLLOW)
    .union(OFlags::CLOEXEC);

/// The names in DIR, less `.` and `..`.
pub(crate) fn entries(dir: &OwnedFd) -> io::Result<Vec<std::ffi::OsString>> {
    let mut names = Vec::new();
    for e in Dir::read_from(dir)? {
        let e = e?;
        let n = e.file_name().to_bytes();
        if n != b"." && n != b".." {
            names.push(OsStr::from_bytes(n).to_os_string());
        }
    }
    // one unit of the control plane's work meter per entry (prevention D, the scale check)
    saman::plane::spend(names.len() as u64);
    Ok(names)
}

/// MODE set on the folder NAME in DIR, never through a link. An `O_PATH` handle names the folder itself (a link there
/// fails the open), and the mode is set through it: `fchmodat(AT_SYMLINK_NOFOLLOW)` needs the `fchmodat2` call, which a
/// container's seccomp list may lack (the 2026-12-13 proof: `Unsupported`, os 95).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn make_openable(dir: &OwnedFd, name: &OsStr, mode: Mode) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let held = openat(
        dir,
        name,
        OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    rustix::fs::chmod(format!("/proc/self/fd/{}", held.as_raw_fd()), mode)?;
    Ok(())
}

/// [`make_openable`] where the system has `fchmodat` with `AT_SYMLINK_NOFOLLOW` of its own (macOS).
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn make_openable(dir: &OwnedFd, name: &OsStr, mode: Mode) -> io::Result<()> {
    rustix::fs::chmodat(dir, name, mode, AtFlags::SYMLINK_NOFOLLOW)?;
    Ok(())
}

/// NAME in DIR removed, whole, or until CUT is full and an entry is left: false then, and the next call goes on. True when NAME
/// is gone. The bytes are `st_blocks × 512` of each folder and of each file that has no other name.
fn remove_at(dir: &OwnedFd, name: &OsStr, cut: &mut Cut) -> io::Result<bool> {
    let st = statat(dir, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if FileType::from_raw_mode(st.st_mode as _) == FileType::Directory {
        // a folder without the owner's read bit (mode 000) cannot be opened by its owner (only root can): it is made
        // writable first, by name and never through a link, then opened (the proof run of 2026-12-12: the runner's job user
        // is no root, and `a_read_only_tree_is_removed` failed there)
        let sub = match openat(dir, name, DIR_NOFOLLOW, Mode::empty()) {
            Ok(sub) => sub,
            Err(rustix::io::Errno::ACCESS) => {
                make_openable(
                    dir,
                    name,
                    Mode::from_raw_mode((st.st_mode & 0o7777) | 0o700),
                )?;
                openat(dir, name, DIR_NOFOLLOW, Mode::empty())?
            }
            Err(e) => return Err(e.into()),
        };
        // a read-only tree (Go's module cache, a read-only checkout) is made writable by its owner to be emptied
        if st.st_mode & 0o700 != 0o700 {
            fchmod(&sub, Mode::from_raw_mode((st.st_mode & 0o7777) | 0o700))?;
        }
        let names = entries(&sub)?;
        for (i, n) in names.iter().enumerate() {
            if !remove_at(&sub, n, cut)? || (cut.full() && i + 1 < names.len()) {
                return Ok(false);
            }
        }
        unlinkat(dir, name, AtFlags::REMOVEDIR)?;
        cut.removed(blocks(&st));
    } else {
        unlinkat(dir, name, AtFlags::empty())?;
        // a file that has another name keeps its blocks
        cut.removed(if st.st_nlink < 2 { blocks(&st) } else { 0 });
    }
    Ok(true)
}
