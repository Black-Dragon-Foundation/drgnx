//! The files that are there and cannot be read: their permissions refuse the read, or the disk fails.
//!
//! Such a file is not a deleted one. Its row keeps the text of the last read, and the `unreadable` table says that this text
//! may be old: an answer that can hold it lags ([`crate::LagWhy::Unreadable`]) and names these files only.
//!
//! - **One writer:** the store's (`snapshot/unread.rs`), by [`Change::Unreads`] alone (a save's own row takes its path out in
//!   the same change). A pass and a worktree's diff say it of everything that they listed, a save of its one path.
//! - **Out:** a read that succeeds, or a file that is not there any more (or is a link, or no regular file: a deletion).
//! - **No event tells that a permission came back**, so the path is neither dirty nor due and no clock looks at it. A query
//!   looks before it answers ([`all_still`]), and only when one of the files changed is the tree listed again. It opens no
//!   file that was refused: it compares the status that the file had then ([`Status`]). It looks at the first [`LOOKED`]
//!   files by path, so its work has a bound; a file past them stays a named lag until a save of it or the next listing.
//!
//! What git does not list has no row here: a file that git does not track, below a folder that cannot be opened, counts as
//! gone, because git names neither the file nor the folder.

use crate::files::{Listed, Probe, probe};
use crate::snapshot::Change;
use crate::store::{CodeStore, StoreError};
use crate::tree::View;
use rusqlite::{Connection, params};
use std::io;
use std::os::fd::AsFd;
use std::path::Path;

/// The most files that one query looks at again ([`all_still`]).
pub const LOOKED: usize = 64;

/// What of a file's status decides whether it can be read, and the time that moves with each change of it (its mode, its
/// owner, an access list, its bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Status {
    ctime_ns: i64,
    mode: u32,
    uid: u32,
    gid: u32,
}

impl Status {
    /// The status of PATH below ROOT_FD now.
    fn now(
        b: &saman::Blocking,
        root_fd: &eitri::Pinned,
        path: &str,
    ) -> Result<Status, eitri::FsError> {
        let m = eitri::stat_beneath(b, root_fd.fd.as_fd(), Path::new(path))?;
        Ok(Status {
            ctime_ns: i64::try_from(m.ctime_ns).unwrap_or(i64::MAX),
            mode: m.mode,
            uid: m.uid,
            gid: m.gid,
        })
    }

    fn encode(self) -> String {
        format!("{} {} {} {}", self.ctime_ns, self.mode, self.uid, self.gid)
    }

    /// The status of a stored text; none of one that this build does not know, which no file has, so a query looks.
    fn decode(text: &str) -> Option<Status> {
        let mut w = text.split(' ');
        let status = Status {
            ctime_ns: w.next()?.parse().ok()?,
            mode: w.next()?.parse().ok()?,
            uid: w.next()?.parse().ok()?,
            gid: w.next()?.parse().ok()?,
        };
        w.next().is_none().then_some(status)
    }
}

/// Why a file that is there gave no bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unread {
    /// Its permissions, or those of a folder above it, refuse the read. With the status that the file had before the read
    /// that was refused: none when that could not be seen, or when only the refusal is known ([`Unread::of_io`]).
    Denied(Option<Status>),
    /// The read failed: the disk, a network file system, or a platform that cannot open the file safely.
    Failed,
}

/// The bytes that READ gives of PATH. When the permissions refuse them, it reads once more after it took the file's status:
/// so a permission that comes back at any moment after that is a change of the status.
pub(crate) fn read_or_why<T>(
    b: &saman::Blocking,
    root_fd: &eitri::Pinned,
    path: &str,
    read: impl Fn() -> Result<T, eitri::FsError>,
) -> Result<T, (eitri::FsError, Option<Unread>)> {
    let first = match read() {
        Ok(t) => return Ok(t),
        Err(e) => e,
    };
    match Unread::of(&first) {
        Some(Unread::Denied(_)) => {
            let status = Status::now(b, root_fd, path).ok();
            read().map_err(|e| {
                let why = match Unread::of(&e) {
                    Some(Unread::Denied(_)) => Some(Unread::Denied(status)),
                    other => other,
                };
                (e, why)
            })
        }
        why => Err((first, why)),
    }
}

impl Unread {
    pub fn as_str(self) -> &'static str {
        match self {
            Unread::Denied(_) => "denied",
            Unread::Failed => "failed",
        }
    }

    /// The reason of a stored word and status. A word that this build does not know is a read that failed.
    fn stored(word: &str, status: Option<&str>) -> Unread {
        match word {
            "denied" => Unread::Denied(status.and_then(Status::decode)),
            _ => Unread::Failed,
        }
    }

    /// The status as the store keeps it beside the word.
    pub(crate) fn status_text(self) -> Option<String> {
        match self {
            Unread::Denied(status) => status.map(Status::encode),
            Unread::Failed => None,
        }
    }

    /// What the refusal E says of the file: why it cannot be read, or none when no regular file is there.
    pub(crate) fn of(e: &eitri::FsError) -> Option<Unread> {
        match e {
            eitri::FsError::Io(e) => Unread::of_io(e),
            eitri::FsError::Unsupported(_) => Some(Unread::Failed),
            eitri::FsError::Link { .. }
            | eitri::FsError::NotRegular
            | eitri::FsError::NotDir
            | eitri::FsError::TooLarge { .. }
            | eitri::FsError::Escapes
            | eitri::FsError::Untrusted { .. } => None,
        }
    }

    /// [`Unread::of`] for a reader that gives an io error ([`crate::ReadFile`]); a refusal inside it is looked at.
    pub(crate) fn of_io(e: &io::Error) -> Option<Unread> {
        if let Some(e) = e.get_ref().and_then(|e| e.downcast_ref::<eitri::FsError>()) {
            return Unread::of(e);
        }
        match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => None,
            io::ErrorKind::PermissionDenied => Some(Unread::Denied(None)),
            _ => Some(Unread::Failed),
        }
    }
}

/// What a listing found: the files it read, and those that are there and cannot be read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    /// Sorted by path.
    pub files: Vec<Listed>,
    pub unread: Vec<(String, Unread)>,
}

impl From<Vec<Listed>> for Found {
    fn from(files: Vec<Listed>) -> Found {
        Found {
            files,
            unread: Vec::new(),
        }
    }
}

/// Whether each of the first [`LOOKED`] files of ROWS (a tree's, at ROOT) is as it was when it could not be read. A refused
/// file is not opened: its status answers. Nothing but a read tells of a disk that failed.
pub fn all_still(b: &saman::Blocking, root: &Path, rows: &[(String, Unread)]) -> bool {
    let Ok(root_fd) = eitri::open_path(b, root, eitri::Kind::Dir) else {
        // the checkout is not there: the listing says what that means
        return rows.is_empty();
    };
    rows.iter().take(LOOKED).all(|(p, why)| match why {
        Unread::Denied(was) => match Status::now(b, &root_fd, p) {
            Ok(now) => *was == Some(now),
            // a folder above it is still closed; a file that is gone is a change
            Err(e) => was.is_none() && matches!(Unread::of(&e), Some(Unread::Denied(_))),
        },
        Unread::Failed => matches!(probe(b, &root_fd, p), Probe::Unread(Unread::Failed)),
    })
}

impl CodeStore {
    /// The files of VIEW's own tree that cannot be read, by path. A worktree's answer is of its own files: where it has
    /// the base's row it was found equal to it, so the base's do not concern it.
    pub async fn unread(&self, view: View) -> Result<Vec<(String, Unread)>, StoreError> {
        Ok(self.handle().read(move |c| rows(c, view)).await?)
    }

    /// The first [`LOOKED`] of [`Self::unread`], and how many there are in all: what a query needs.
    pub async fn unread_first(
        &self,
        view: View,
    ) -> Result<(Vec<(String, Unread)>, usize), StoreError> {
        Ok(self
            .handle()
            .read(move |c| {
                let first = some_rows(c, view, i64::try_from(LOOKED).unwrap_or(i64::MAX))?;
                if first.len() < LOOKED {
                    let all = first.len();
                    return Ok((first, all));
                }
                let all: i64 = c.query_row(
                    "select count(*) from unreadable where tree = ?1",
                    [view.tree()],
                    |r| r.get(0),
                )?;
                Ok((first, usize::try_from(all).unwrap_or(usize::MAX)))
            })
            .await?)
    }
}

pub(crate) fn rows(c: &Connection, view: View) -> urdr::Result<Vec<(String, Unread)>> {
    // SQLite reads a negative limit as none
    some_rows(c, view, -1)
}

fn some_rows(c: &Connection, view: View, most: i64) -> urdr::Result<Vec<(String, Unread)>> {
    Ok(c.prepare(
        "select path, why, status from unreadable where tree = ?1 order by path limit ?2",
    )?
    .query_map(params![view.tree(), most], |r| {
        let (why, status): (String, Option<String>) = (r.get(1)?, r.get(2)?);
        Ok((r.get(0)?, Unread::stored(&why, status.as_deref())))
    })?
    .collect::<Result<_, _>>()?)
}

/// The change that takes PATH out of VIEW's files that cannot be read: a save at SEQ read it, and its row is as it was.
pub(crate) fn readable(view: View, path: &str, at: i64, seq: u64) -> Change {
    Change::Unreads {
        view,
        scope: Some(vec![path.to_string()]),
        found: Vec::new(),
        at,
        mark: seq,
    }
}

#[cfg(test)]
mod tests {
    //! test-pattern: pure (errors made here, and files whose status the row sets).
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A query's look compares the status of a refused file and does not open it: these files can be read all the time, and
    /// they count as they were until their status moves. It looks at [`LOOKED`] files and no more.
    #[test]
    fn a_look_compares_the_status_of_a_bounded_number_of_files() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let root = eitri::fs::canonicalize(b, dir.path()).unwrap();
            let fd = eitri::open_path(b, &root, eitri::Kind::Dir).unwrap();
            let names: Vec<String> = (0..=LOOKED).map(|i| format!("f{i:03}")).collect();
            for n in &names {
                eitri::fs::write(b, root.join(n), "text").unwrap();
            }
            let rows = || -> Vec<(String, Unread)> {
                let row = |n: &String| {
                    let status = Status::now(b, &fd, n).unwrap();
                    (n.clone(), Unread::Denied(Some(status)))
                };
                names.iter().map(row).collect()
            };
            let mode = |n: &str, bits| {
                let to = std::fs::Permissions::from_mode(bits);
                eitri::fs::set_permissions(b, root.join(n), to).unwrap();
            };
            let was = rows();
            assert!(all_still(b, &root, &was));
            // the file past the bound is not looked at
            mode(&names[LOOKED], 0o600);
            assert!(all_still(b, &root, &was));
            // the last one within it is
            mode(&names[LOOKED - 1], 0o600);
            assert!(!all_still(b, &root, &was));
            let was = rows();
            assert!(all_still(b, &root, &was));
            eitri::fs::remove_file(b, root.join(&names[0])).unwrap();
            assert!(!all_still(b, &root, &was), "gone");
            // a file whose folder was closed: it is seen again, or it is gone
            for n in [&names[0], &names[1]] {
                let row = (n.clone(), Unread::Denied(None));
                assert!(!all_still(b, &root, &[row]), "{n}");
            }
        })
        .unwrap()
    }

    /// Only what says that no regular file is there is a deletion; each other error is a file that cannot be read.
    #[test]
    fn an_error_is_a_deletion_only_when_it_says_that_no_file_is_there() {
        let io = |k: io::ErrorKind| Unread::of_io(&io::Error::from(k));
        assert_eq!(io(io::ErrorKind::NotFound), None);
        assert_eq!(io(io::ErrorKind::NotADirectory), None);
        assert_eq!(
            io(io::ErrorKind::PermissionDenied),
            Some(Unread::Denied(None))
        );
        assert_eq!(
            io(io::ErrorKind::StaleNetworkFileHandle),
            Some(Unread::Failed)
        );
        assert_eq!(io(io::ErrorKind::Other), Some(Unread::Failed));
        // a reader of the hub wraps eitri's refusals
        let wrapped = |e: eitri::FsError| Unread::of_io(&io::Error::from(e));
        assert_eq!(wrapped(eitri::FsError::NotRegular), None);
        assert_eq!(
            wrapped(eitri::FsError::Link {
                path: "core/a.el".into()
            }),
            None
        );
        assert_eq!(
            wrapped(eitri::FsError::Io(io::ErrorKind::PermissionDenied.into())),
            Some(Unread::Denied(None))
        );
    }

    /// What is stored comes back. A word of a later build is a reason, never an error or a file that counts as read, and a
    /// status that this build does not know is none.
    #[test]
    fn a_stored_reason_comes_back_and_one_that_is_not_known_is_a_read_that_failed() {
        let status = Status {
            ctime_ns: 1_700_000_000_123_456_789,
            mode: 0o100_000,
            uid: 0,
            gid: 7,
        };
        for why in [
            Unread::Denied(Some(status)),
            Unread::Denied(None),
            Unread::Failed,
        ] {
            let stored = why.status_text();
            assert_eq!(Unread::stored(why.as_str(), stored.as_deref()), why);
        }
        assert_eq!(Unread::stored("a-later-word", None), Unread::Failed);
        for text in ["", "1 2 3", "1 2 3 4 5", "1 2 x 4"] {
            assert_eq!(Unread::stored("denied", Some(text)), Unread::Denied(None));
        }
    }
}
