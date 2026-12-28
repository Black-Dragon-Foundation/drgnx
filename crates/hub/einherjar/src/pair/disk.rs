//! The disk path (docs/develop/hub.md, "Pair mode"): a paired chat's write of a file no editor has open lands on disk
//! here, atomically, as the agent's own version in the edit history.
//!
//! - **Only over what the agent read.** An existing file is written only when its content hash equals the last read
//!   the hub served the session ([`CHANGED`] otherwise, [`UNREAD`] without a read); a file that does not exist is
//!   created by a whole-file write.  Hashes are of the canonical text (no BOM, LF), so a read and the disk compare
//!   whatever their line ends.
//! - **The file's form is kept**: its BOM and its CRLF line ends go back on the new text ([`Form`]).
//! - **The safe write** (`eitri::safe`): the new file gets the old file's mode, owner (when the hub may set it), ACLs,
//!   extended attributes and SELinux context, and takes the file's name in one step, only when the file still holds the
//!   bytes that were read here; a text that comes at the write goes back.  A hard link is broken on purpose: the other
//!   names keep the old text.  The door's gate resolved a link to its target inside the checkout, so the target is
//!   written; a link left at the name (one that names nothing) is refused.  The Search view's writes ([`replace`] too)
//!   share this path.
//! - **Folders**: missing parents inside the checkout are made only after every check has passed, and removed again
//!   when the write then fails, so a refused write leaves nothing behind.
//! - **Recorded and written in one step**: the caller's record (the history's `on_agent_write`) gets the write as a
//!   [`Landing`] and runs it inside its own step.  So nothing reads the old file against the new record, and a write
//!   that fails has no record.

use std::ffi::OsStr;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};
use std::sync::{Arc, Mutex};

use rustix::fs::{AtFlags, FileType, Mode, OFlags};
use rustix::io::Errno;
use sha2::Digest;

use super::Refusal;
use super::door::WriteKind;
use super::writes::Served;
use crate::history::Landing;

/// What a write of an existing file answers when the disk is not what the session read.
pub const CHANGED: &str = "changed since you read it; read it with read_file";

/// What a write of an existing file answers when the session never read it.
pub const UNREAD: &str = "you have not read it yet; read it with read_file, then retry";

/// The caller's record of the new bytes, with the writing thread's token: it is given the [`Landing`] (the rename), so
/// the history can record and rename in one step.  A record that does not land the write leaves that to [`replace`].
pub type Record = Box<dyn FnOnce(&saman::Blocking, &Path, &[u8], &Arc<Landing>) + Send>;

/// A file's form: a byte-order mark and CRLF line ends.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Form {
    pub bom: bool,
    pub crlf: bool,
}

impl Form {
    /// RAW's form: a leading BOM; CRLF when its first line end is one.
    pub fn of(raw: &str) -> Form {
        let body = raw.strip_prefix('\u{feff}').unwrap_or(raw);
        Form {
            bom: body.len() != raw.len(),
            crlf: body
                .find('\n')
                .is_some_and(|i| i > 0 && &body[i - 1..i] == "\r"),
        }
    }

    /// TEXT (canonical) in this form.
    pub fn render(self, text: &str) -> String {
        let mut out = String::with_capacity(text.len() + 3);
        if self.bom {
            out.push('\u{feff}');
        }
        if self.crlf {
            out.push_str(&text.replace("\r\n", "\n").replace('\n', "\r\n"));
        } else {
            out.push_str(text);
        }
        out
    }
}

/// RAW without its BOM, with LF line ends.
pub fn canonical(raw: &str) -> String {
    raw.strip_prefix('\u{feff}')
        .unwrap_or(raw)
        .replace("\r\n", "\n")
}

/// SHA-256 in hex of RAW's canonical text.
pub fn content_hash(raw: &str) -> String {
    sha2::Sha256::digest(canonical(raw).as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The new text of a file whose disk text is DISK (none: it does not exist), written by KIND over the session's read
/// SERVED: its canonical text, or why not.
pub fn plan(
    disk: Option<&str>,
    served: Option<&Served>,
    kind: &WriteKind,
) -> Result<String, Refusal> {
    let Some(disk) = disk else {
        return match kind {
            WriteKind::Whole { content } => Ok(canonical(content)),
            WriteKind::Edit { .. } => Err(Refusal(
                "the file does not exist; create it with write_file".into(),
            )),
        };
    };
    let Some(served) = served else {
        return Err(Refusal(UNREAD.into()));
    };
    if content_hash(&served.text) != content_hash(disk) {
        return Err(Refusal(CHANGED.into()));
    }
    let text = canonical(disk);
    match kind {
        WriteKind::Whole { content } => Ok(canonical(content)),
        WriteKind::Edit { old, new } => {
            let (old, new) = (canonical(old), canonical(new));
            if old.is_empty() {
                return Err(Refusal(format!(
                    "old is empty: give the exact text to replace; {CHANGED}"
                )));
            }
            match text.match_indices(&old).count() {
                1 => Ok(text.replacen(&old, &new, 1)),
                0 => Err(Refusal(format!("old is not in the file: {CHANGED}"))),
                _ => Err(Refusal(
                    "old matches more than once in the file; give more of it".into(),
                )),
            }
        }
    }
}

fn io(what: &str, e: impl std::fmt::Display) -> Refusal {
    Refusal(format!("{what}: {e}"))
}

/// The folder beneath ROOT_FD at the names NAMES, made where missing when MAKE (each one made pushed on MADE with its
/// parent's fd); none when a folder is missing and not MAKE.
fn folders(
    b: &saman::Blocking,
    root: BorrowedFd<'_>,
    names: &[&OsStr],
    make: bool,
    made: &mut Vec<(OwnedFd, Vec<u8>)>,
) -> Result<Option<OwnedFd>, Refusal> {
    let mut cur = rustix::io::fcntl_dupfd_cloexec(root, 0).map_err(|e| io("the checkout", e))?;
    for n in names {
        let next = match eitri::open_beneath(b, cur.as_fd(), Path::new(n), eitri::Kind::Dir) {
            Ok(p) => p.fd,
            Err(eitri::FsError::Io(e)) if e.kind() == std::io::ErrorKind::NotFound => {
                if !make {
                    return Ok(None);
                }
                rustix::fs::mkdirat(cur.as_fd(), *n, Mode::from_raw_mode(0o777))
                    .map_err(|e| io("a folder", e))?;
                let fd = eitri::open_beneath(b, cur.as_fd(), Path::new(n), eitri::Kind::Dir)
                    .map_err(|e| io("a folder", e))?
                    .fd;
                made.push((cur, n.as_bytes().to_vec()));
                cur = fd;
                continue;
            }
            Err(e) => return Err(io(&Path::new(n).display().to_string(), e)),
        };
        cur = next;
    }
    Ok(Some(cur))
}

/// The folders MADE removed again, deepest first.
fn unmake(_b: &saman::Blocking, made: Vec<(OwnedFd, Vec<u8>)>) {
    for (parent, name) in made.into_iter().rev() {
        annall::done(
            rustix::fs::unlinkat(parent.as_fd(), OsStr::from_bytes(&name), AtFlags::REMOVEDIR),
            "rustix::fs::unlinkat",
        );
    }
}

/// Whether PATH names a side file of a write ([`eitri::safe`]): a write under way, never a file of the project.
pub fn is_temporary(path: &Path) -> bool {
    eitri::safe::is_side(path)
}

/// The write of KIND to REAL (resolved, inside ROOT) over the session's read SERVED: atomic, its form and attributes
/// kept, RECORD told the bytes before the rename.  The new canonical text and the files that hold a text which the write
/// set aside, or why not (and then nothing is left behind).  Blocking.
pub fn write(
    b: &saman::Blocking,
    root: &Path,
    real: &Path,
    served: Option<&Served>,
    kind: &WriteKind,
    record: Option<Record>,
) -> Result<(String, Vec<std::path::PathBuf>), Refusal> {
    let mut new = String::new();
    let done = replace(
        b,
        root,
        real,
        |raw| {
            let raw = raw
                .map(|b| {
                    std::str::from_utf8(b).map_err(|_| {
                        Refusal(format!(
                            "{}: not UTF-8 text; it is not written",
                            real.display()
                        ))
                    })
                })
                .transpose()?;
            new = plan(raw, served, kind)?;
            let form = raw.map(Form::of).unwrap_or_default();
            Ok(form.render(&new).into_bytes())
        },
        record,
        Some(CHANGED),
    )?;
    let (lost, kept) = done.into_parts();
    if !lost.is_empty() {
        tracing::info!(file = %real.display(), "a pair write did not keep: {}", lost.join(", "));
    }
    Ok((new, kept))
}

/// The bytes of REAL (resolved, inside ROOT) replaced by what MAKE gives for its bytes now (none: it does not exist),
/// by the safe write ([`eitri::safe`]): atomic, its mode, owner and attributes kept, RECORD given the bytes and the
/// write. A file that no longer holds the bytes that were read is left as it is: the refusal is RACED, or without it the
/// safe write's own words. Why not, else what the write did not keep and the texts that it set aside; a refusal leaves
/// nothing behind. Blocking.
pub fn replace(
    b2: &saman::Blocking,
    root: &Path,
    real: &Path,
    make: impl FnOnce(Option<&[u8]>) -> Result<Vec<u8>, Refusal>,
    record: Option<Record>,
    raced: Option<&str>,
) -> Result<eitri::safe::Done, Refusal> {
    let root = eitri::fs::canonicalize(b2, root).map_err(|e| io(&root.display().to_string(), e))?;
    let rel = real
        .strip_prefix(&root)
        .map_err(|_| Refusal(format!("{}: outside your project", real.display())))?;
    let mut names: Vec<&OsStr> = Vec::new();
    for c in rel.components() {
        match c {
            Component::Normal(n) => names.push(n),
            _ => return Err(Refusal(format!("{}: not a plain path", real.display()))),
        }
    }
    let Some(name) = names.pop() else {
        return Err(Refusal("the path names no file".into()));
    };
    let root_fd =
        eitri::open_path(b2, &root, eitri::Kind::Dir).map_err(|e| io("the checkout", e))?;
    // every check before anything is made: the parent as it is, the file, its text and the plan
    let mut none = Vec::new();
    let parent = folders(b2, root_fd.fd.as_fd(), &names, false, &mut none)?;
    let old = match &parent {
        None => None,
        Some(p) => match rustix::fs::openat(
            p.as_fd(),
            name,
            OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NONBLOCK | OFlags::NOCTTY,
            Mode::empty(),
        ) {
            Ok(fd) => Some(fd),
            Err(Errno::NOENT) => None,
            Err(Errno::LOOP) => {
                return Err(Refusal(format!(
                    "{}: a link that names nothing inside your project; it is not written",
                    real.display()
                )));
            }
            Err(e) => return Err(io(&real.display().to_string(), e)),
        },
    };
    let raw = match old {
        None => None,
        Some(fd) => {
            let st = rustix::fs::fstat(&fd).map_err(|e| io(&real.display().to_string(), e))?;
            if FileType::from_raw_mode(st.st_mode) != FileType::RegularFile {
                return Err(Refusal(format!("{}: not a regular file", real.display())));
            }
            let mut buf = Vec::new();
            std::io::Read::read_to_end(&mut std::fs::File::from(fd), &mut buf)
                .map_err(|e| io(&real.display().to_string(), e))?;
            Some(buf)
        }
    };
    let bytes = make(raw.as_deref())?;
    // the checks passed: the folders, the record, the write
    let mut made = Vec::new();
    let done = (|| -> Result<eitri::safe::Done, Refusal> {
        if parent.is_none() {
            folders(b2, root_fd.fd.as_fd(), &names, true, &mut made)?
                .ok_or_else(|| Refusal("a folder could not be made".into()))?;
        }
        let expected = raw.as_deref().map(eitri::safe::id);
        let request = eitri::safe::Request {
            path: real,
            expected,
            new: Some(&bytes),
            mode: None,
            op: "pair-write",
            root: Some(&root),
        };
        // the files and their syncs here: the record's thread only compares and exchanges
        let prepared = eitri::safe::prepare(b2, &request).map_err(|r| refusal(&r, raced))?;
        let waits = Arc::new(Mutex::new(Some(prepared)));
        let exchanged = Arc::new(Mutex::new(None));
        let landing = Landing::new({
            let (waits, exchanged) = (waits.clone(), exchanged.clone());
            move |_| {
                let Some(prepared) = saman::lock(&waits).take() else {
                    return Err(villa::Error::internal("the write of the file ran before"));
                };
                let landed: eitri::safe::Landed = prepared.land();
                let written = landed.is_written();
                *saman::lock(&exchanged) = Some(landed);
                if written {
                    Ok(())
                } else {
                    Err(villa::Error::refused("the file was not written"))
                }
            }
        });
        if let Some(r) = record {
            r(b2, real, &bytes, &landing);
        }
        let ran = landing.end(b2);
        let Some(landed) = saman::lock(&exchanged).take() else {
            return Err(Refusal(match ran {
                Ok(()) => "the write of the file did not end".into(),
                Err(e) => e.to_string(),
            }));
        };
        landed.finish().map_err(|r| refusal(&r, raced))
    })();
    match done {
        Ok(done) => Ok(done),
        Err(e) => {
            unmake(b2, made);
            Err(e)
        }
    }
}

/// What a refused safe write says to the caller: RACED for a file that got another text, where no text was set aside;
/// else the safe write's own words, which name the file, the reason and the kept texts.
fn refusal(refused: &eitri::safe::Refused, raced: Option<&str>) -> Refusal {
    use eitri::safe::Why;
    match raced {
        Some(words)
            if refused.kept.is_empty()
                && !refused.written
                && matches!(
                    refused.why,
                    Why::ChangedBefore | Why::ChangedAtTheWrite | Why::Gone
                ) =>
        {
            Refusal(words.into())
        }
        _ => Refusal(refused.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(text: &str) -> Served {
        Served {
            text: text.into(),
            version: None,
        }
    }

    fn whole(c: &str) -> WriteKind {
        WriteKind::Whole { content: c.into() }
    }

    /// [D] A file whose disk text is not the session's last read is refused, and so is one it never read; a file that
    /// does not exist is created by a whole-file write without a read.
    #[test]
    fn hash_precondition_refuses_a_changed_file() {
        let r = plan(Some("b\n"), Some(&read("a\n")), &whole("c\n")).unwrap_err();
        assert_eq!(r.0, CHANGED);
        let r = plan(Some("a\n"), None, &whole("c\n")).unwrap_err();
        assert_eq!(r.0, UNREAD);
        assert_eq!(plan(None, None, &whole("c\n")).unwrap(), "c\n");
        assert_eq!(
            plan(Some("a\n"), Some(&read("a\n")), &whole("c\n")).unwrap(),
            "c\n"
        );
        let edit = WriteKind::Edit {
            old: "a".into(),
            new: "z".into(),
        };
        assert!(plan(Some("b\n"), Some(&read("a\n")), &edit).is_err());
        assert_eq!(plan(Some("a\n"), Some(&read("a\n")), &edit).unwrap(), "z\n");
    }

    /// [D] CRLF line ends and a BOM are kept: the read (served raw from disk, or canonical from an editor) matches the
    /// disk whatever its line ends, and the new text goes back in the file's form.
    #[test]
    fn crlf_and_bom_are_kept() {
        let disk = "\u{feff}one\r\ntwo\r\n";
        let f = Form::of(disk);
        assert_eq!(
            f,
            Form {
                bom: true,
                crlf: true
            }
        );
        let new = plan(Some(disk), Some(&read("one\ntwo\n")), &whole("one\nTWO\n")).unwrap();
        assert_eq!(f.render(&new), "\u{feff}one\r\nTWO\r\n");
        let edit = WriteKind::Edit {
            old: "one\r\ntwo".into(),
            new: "1\n2".into(),
        };
        let new = plan(Some(disk), Some(&read(disk)), &edit).unwrap();
        assert_eq!(f.render(&new), "\u{feff}1\r\n2\r\n");
        assert_eq!(Form::of("a\nb\r\n"), Form::default());
    }

    fn xattr(f: &Path, name: &str) -> Option<Vec<u8>> {
        let mut v = vec![0u8; 1 << 12];
        let n = rustix::fs::getxattr(f, name, &mut v[..]).ok()?;
        Some(v[..n].to_vec())
    }

    /// [D] A replaced file keeps the old one's attributes: its SELinux context is the same after the write (a
    /// confined hub may not set it, but the new file already has it: not reported as lost), a user attribute is
    /// copied, and nothing is reported lost.
    #[test]
    fn attributes_are_kept_and_only_real_losses_reported() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, d.path()).unwrap();
            let f = root.join("a.txt");
            eitri::fs::write(b, &f, "one\n").unwrap();
            let user =
                rustix::fs::setxattr(&f, "user.drgnx", b"1", rustix::fs::XattrFlags::empty())
                    .is_ok();
            let label = xattr(&f, "security.selinux");
            let lost = replace(b, &root, &f, |_| Ok(b"two\n".to_vec()), None, None).unwrap();
            assert_eq!(eitri::fs::read_to_string(b, &f).unwrap(), "two\n");
            assert_eq!(
                xattr(&f, "security.selinux"),
                label,
                "the SELinux context changed"
            );
            if user {
                assert_eq!(xattr(&f, "user.drgnx").as_deref(), Some(&b"1"[..]));
            }
            let (lost, _) = lost.into_parts();
            assert!(lost.is_empty(), "{lost:?}");
        })
        .unwrap();
    }

    /// [D] A file that a program has open for writing is not written, at once, and the words say why.
    #[test]
    fn a_file_that_a_program_writes_is_refused_and_named() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, d.path()).unwrap();
            let f = root.join("a.txt");
            eitri::fs::write(b, &f, "one\n").unwrap();
            let held = eitri::fs::append(b, &f, false).unwrap();
            let refused = replace(b, &root, &f, |_| Ok(b"two\n".to_vec()), None, Some(CHANGED))
                .expect_err("a program has the file open");
            assert!(
                refused.0.contains("open for writing") && refused.0.contains("a.txt"),
                "{}",
                refused.0
            );
            assert_eq!(eitri::fs::read_to_string(b, &f).unwrap(), "one\n");
            drop(held);
        })
        .unwrap();
    }

    /// [D] Missing folders are made inside the checkout, never for a path outside it.
    #[test]
    fn parent_folders_are_created_inside_the_checkout_only() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, d.path()).unwrap();
            eitri::fs::create_dir(b, root.join("co")).unwrap();
            let co = root.join("co");
            let f = co.join("x/y/new.txt");
            assert_eq!(
                write(b, &co, &f, None, &whole("hi\n"), None).unwrap().0,
                "hi\n"
            );
            assert_eq!(eitri::fs::read_to_string(b, &f).unwrap(), "hi\n");
            let out = root.join("out/new.txt");
            assert!(write(b, &co, &out, None, &whole("hi\n"), None).is_err());
            assert!(
                !eitri::fs::present(b, root.join("out")),
                "nothing made outside the checkout"
            );
        })
        .unwrap();
    }

    /// [D] A write that fails after its folders were made (a name too long for the file system) removes them; a
    /// refused write (an edit of a file that does not exist) makes none.
    #[test]
    fn a_failed_write_removes_the_folders_it_made() {
        saman::entry(|b| {
            let d = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, d.path()).unwrap();
            let long = "n".repeat(300);
            let f = root.join("a/b").join(&long);
            assert!(write(b, &root, &f, None, &whole("x\n"), None).is_err());
            assert!(
                !eitri::fs::present(b, root.join("a")),
                "the folders it made are gone"
            );
            let edit = WriteKind::Edit {
                old: "a".into(),
                new: "b".into(),
            };
            assert!(write(b, &root, &root.join("c/d.txt"), None, &edit, None).is_err());
            assert!(!eitri::fs::present(b, root.join("c")));
            let names: Vec<_> = eitri::fs::read_dir(b, &root).unwrap().collect();
            assert!(names.is_empty(), "nothing left behind: {names:?}");
        })
        .unwrap();
    }
}
