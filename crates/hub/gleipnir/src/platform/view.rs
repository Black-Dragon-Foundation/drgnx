//! The read-only view of one folder that keeps private files back (docs/develop/gleipnir.md, "The private view"): what
//! the file system server ([`serve`]) asks at each request.
//!
//! - **A file is judged when it is opened**, by the name it was asked for and by the path that the opened file has now
//!   (`/proc/self/fd`). The text is read from that same open file, so a swap after the judgement changes nothing.
//! - **No link is followed**, in any part of a path. A server hands out a link as a link, and the kernel of the reader
//!   resolves it through the view again.
//! - **The view keeps no list.** The [`Rule`] is asked each time. An open file is judged again at its next read when the
//!   rule's number moved, and it stays refused from then on.
//! - **Names and sizes are seen**, also of a private file. A folder that the rule refuses has no listing.

pub mod serve;

use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::os::fd::{AsFd as _, OwnedFd};
use std::os::unix::ffi::{OsStrExt as _, OsStringExt as _};
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use eitri::{FsError, Kind};
use rustix::fs::{AtFlags, FileType};

/// A rule's answer on its way.
pub type Answer<'a> = Pin<Box<dyn Future<Output = Option<String>> + Send + 'a>>;

/// Who says what is private.
pub trait Rule: Send + Sync {
    /// Why no text of the file, or no listing of the folder, at PATH (absolute, with no link) is given; none: it may be.
    /// When it is not known what is private, that is a reason.
    fn refuses(&self, path: PathBuf) -> Answer<'_>;

    /// Another number each time another answer can come.
    fn number(&self) -> u64;
}

/// Why the view does not give what was asked.
#[derive(Debug)]
pub enum Refused {
    /// The rule keeps it back, or it cannot be judged.
    Private(String),
    /// The disk does not give it: it is not there, a link is on the way, or an error.
    Disk(FsError),
}

impl From<FsError> for Refused {
    fn from(e: FsError) -> Refused {
        Refused::Disk(e)
    }
}

impl From<rustix::io::Errno> for Refused {
    fn from(e: rustix::io::Errno) -> Refused {
        Refused::Disk(e.into())
    }
}

impl From<std::io::Error> for Refused {
    fn from(e: std::io::Error) -> Refused {
        Refused::Disk(e.into())
    }
}

/// What a name in the view is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Entry {
    File,
    Dir,
    Link,
    /// A socket, a pipe or a device: never opened.
    Other,
}

impl Entry {
    fn of(kind: FileType) -> Entry {
        match kind {
            FileType::RegularFile => Entry::File,
            FileType::Directory => Entry::Dir,
            FileType::Symlink => Entry::Link,
            _ => Entry::Other,
        }
    }
}

/// What `stat` says of a name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Attr {
    pub kind: Entry,
    pub size: u64,
    /// The permission bits.
    pub mode: u32,
    pub mtime_s: i64,
}

/// A file that the view opened and judged.
#[derive(Debug)]
pub struct Opened {
    file: Arc<File>,
    asked: PathBuf,
    /// The rule's number that the last judgement was made under.
    judged: AtomicU64,
    refused: AtomicBool,
    seen: Attr,
}

impl Opened {
    /// What the file was when it was opened.
    pub fn attr(&self) -> Attr {
        self.seen
    }
}

/// The view of one folder. Each path of its methods is relative to that folder; the empty path is the folder.
#[derive(Debug)]
pub struct View<R> {
    root: PathBuf,
    dir: Arc<OwnedFd>,
    rule: R,
}

/// Runs disk work away from the request's task.
async fn disk<T: Send + 'static>(
    work: impl FnOnce(&saman::Blocking) -> Result<T, Refused> + Send + 'static,
) -> Result<T, Refused> {
    saman::spawn_blocking("private-view", work)
        .await
        .map_err(|e| Refused::Disk(std::io::Error::other(e.to_string()).into()))?
}

/// REL holds names only: no root, no `..`, no `.`.
fn names_only(rel: &Path) -> Result<(), Refused> {
    let plain = rel.components().all(|c| matches!(c, Component::Normal(_)));
    plain.then_some(()).ok_or(Refused::Disk(FsError::Escapes))
}

/// The folder of REL, pinned with no link followed, and REL's last name.
fn parent_of<'a>(
    b: &saman::Blocking,
    dir: &OwnedFd,
    rel: &'a Path,
) -> Result<(OwnedFd, &'a OsStr), Refused> {
    let name = rel.file_name().ok_or(Refused::Disk(FsError::Escapes))?;
    let parent = rel.parent().filter(|p| !p.as_os_str().is_empty());
    let parent = parent.unwrap_or(Path::new("."));
    let pinned = eitri::open_beneath(b, dir.as_fd(), parent, Kind::Dir)?;
    Ok((pinned.fd, name))
}

/// The path that the open file FD has now.
fn path_now(b: &saman::Blocking, fd: &impl std::os::fd::AsRawFd) -> Result<PathBuf, Refused> {
    Ok(eitri::fs::read_link(
        b,
        format!("/proc/self/fd/{}", fd.as_raw_fd()),
    )?)
}

/// The path that FILE has now; a file with no name has none to judge.
fn named_path(b: &saman::Blocking, file: &File) -> Result<PathBuf, Refused> {
    if rustix::fs::fstat(file)?.st_nlink == 0 {
        return Err(Refused::Disk(
            std::io::Error::from(std::io::ErrorKind::NotFound).into(),
        ));
    }
    path_now(b, &file.as_fd())
}

fn attr_of(st: &rustix::fs::Stat) -> Attr {
    Attr {
        kind: Entry::of(FileType::from_raw_mode(st.st_mode)),
        size: u64::try_from(st.st_size).unwrap_or(0),
        mode: st.st_mode & 0o7777,
        mtime_s: st.st_mtime,
    }
}

impl<R: Rule> View<R> {
    /// The view of the folder ROOT, an absolute path with no link in it.
    pub async fn new(root: PathBuf, rule: R) -> Result<View<R>, Refused> {
        let at = root.clone();
        let dir = disk(move |b| {
            let flags = rustix::fs::OFlags::PATH
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC;
            let top = rustix::fs::open("/", flags, rustix::fs::Mode::empty())?;
            let rel = at
                .strip_prefix("/")
                .map_err(|_| Refused::Disk(FsError::Escapes))?;
            Ok(eitri::open_beneath(b, top.as_fd(), rel, Kind::Dir)?.fd)
        })
        .await?;
        Ok(View {
            root,
            dir: Arc::new(dir),
            rule,
        })
    }

    pub fn rule(&self) -> &R {
        &self.rule
    }

    /// What REL is. A private file has its name and its size.
    pub async fn attr(&self, rel: &Path) -> Result<Attr, Refused> {
        names_only(rel)?;
        let (dir, rel) = (self.dir.clone(), rel.to_path_buf());
        disk(move |b| {
            if rel.as_os_str().is_empty() {
                return Ok(attr_of(&rustix::fs::fstat(&*dir)?));
            }
            let (parent, name) = parent_of(b, &dir, &rel)?;
            let st = rustix::fs::statat(&parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
            Ok(attr_of(&st))
        })
        .await
    }

    /// Where the link REL points, as it is written. Nothing is followed.
    pub async fn link(&self, rel: &Path) -> Result<PathBuf, Refused> {
        names_only(rel)?;
        let (dir, rel) = (self.dir.clone(), rel.to_path_buf());
        disk(move |b| {
            let (parent, name) = parent_of(b, &dir, &rel)?;
            let to = rustix::fs::readlinkat(&parent, name, Vec::new())?;
            Ok(PathBuf::from(OsString::from_vec(to.into_bytes())))
        })
        .await
    }

    /// The names in the folder REL, sorted.
    pub async fn list(&self, rel: &Path) -> Result<Vec<(OsString, Entry)>, Refused> {
        names_only(rel)?;
        let (dir, at) = (self.dir.clone(), rel.to_path_buf());
        let (folder, now) = disk(move |b| {
            let at = if at.as_os_str().is_empty() {
                Path::new(".")
            } else {
                &at
            };
            let folder = eitri::open_beneath(b, dir.as_fd(), at, Kind::Dir)?.fd;
            let now = path_now(b, &folder)?;
            Ok((folder, now))
        })
        .await?;
        self.judge(&self.asked(rel), now).await?;
        disk(move |_b: &saman::Blocking| {
            let mut names = Vec::new();
            // the pinned folder is open for its path only: the names are read through a second open of the same folder
            let flags = rustix::fs::OFlags::RDONLY
                | rustix::fs::OFlags::DIRECTORY
                | rustix::fs::OFlags::CLOEXEC;
            let read = rustix::fs::openat(&folder, ".", flags, rustix::fs::Mode::empty())?;
            for entry in rustix::fs::Dir::new(read)? {
                let entry = entry?;
                let name = entry.file_name().to_bytes();
                if name == b"." || name == b".." {
                    continue;
                }
                let kind = match entry.file_type() {
                    FileType::Unknown => {
                        let st = rustix::fs::statat(
                            &folder,
                            entry.file_name(),
                            AtFlags::SYMLINK_NOFOLLOW,
                        )?;
                        FileType::from_raw_mode(st.st_mode)
                    }
                    known => known,
                };
                names.push((OsStr::from_bytes(name).to_os_string(), Entry::of(kind)));
            }
            names.sort_by(|a, b| a.0.cmp(&b.0));
            Ok(names)
        })
        .await
    }

    /// The regular file REL, opened and judged.
    pub async fn open(&self, rel: &Path) -> Result<Opened, Refused> {
        names_only(rel)?;
        let asked = self.asked(rel);
        // before the judgement, so a change while it runs has the file judged again
        let judged = self.rule.number();
        let at = asked.clone();
        // one step of disk work for the file and its path of now: each step is a hop to another thread
        let (file, now, seen) = disk(move |b| {
            let file = Arc::new(eitri::open_read(b, &at)?);
            let now = named_path(b, &file)?;
            let seen = attr_of(&rustix::fs::fstat(&*file)?);
            Ok((file, now, seen))
        })
        .await?;
        self.judge(&asked, now).await?;
        Ok(Opened {
            file,
            asked,
            judged: AtomicU64::new(judged),
            refused: AtomicBool::new(false),
            seen,
        })
    }

    /// At most LEN bytes of OPENED from OFFSET; fewer only at the end of the file.
    pub async fn read(&self, opened: &Opened, offset: u64, len: usize) -> Result<Vec<u8>, Refused> {
        let number = self.rule.number();
        if opened.judged.load(Ordering::SeqCst) != number {
            if let Err(why) = self.judge_file(&opened.file, &opened.asked).await {
                opened.refused.store(true, Ordering::SeqCst);
                return Err(why);
            }
            opened.judged.store(number, Ordering::SeqCst);
        }
        if opened.refused.load(Ordering::SeqCst) {
            return Err(Refused::Private(
                "it became private while it was open".to_owned(),
            ));
        }
        let file = opened.file.clone();
        disk(move |_| {
            let mut buf = vec![0; len];
            let mut done = 0;
            while done < len {
                match rustix::io::pread(&*file, &mut buf[done..], offset + done as u64)? {
                    0 => break,
                    n => done += n,
                }
            }
            buf.truncate(done);
            Ok(buf)
        })
        .await
    }

    fn asked(&self, rel: &Path) -> PathBuf {
        if rel.as_os_str().is_empty() {
            self.root.clone()
        } else {
            self.root.join(rel)
        }
    }

    async fn judge_file(&self, file: &Arc<File>, asked: &Path) -> Result<(), Refused> {
        let file = file.clone();
        let now = disk(move |b| named_path(b, &file)).await?;
        self.judge(asked, now).await
    }

    /// ASKED and NOW may both be given out, and NOW is still below the folder.
    async fn judge(&self, asked: &Path, now: PathBuf) -> Result<(), Refused> {
        if !now.starts_with(&self.root) {
            return Err(Refused::Private(
                "it left the folder of the view".to_owned(),
            ));
        }
        let other = (now != asked).then(|| asked.to_path_buf());
        for path in [Some(now), other].into_iter().flatten() {
            if let Some(why) = self.rule.refuses(path).await {
                return Err(Refused::Private(why));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
