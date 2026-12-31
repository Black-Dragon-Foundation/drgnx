//! A listed file under a second name. The list judges names, so by itself it allows a hard link to a listed file under its
//! other name. A file with more than one name is compared, by device and inode, with the files that the user's entries
//! name: the files of the file entries, what a glob matches, and all of a folder, each also in the other checkouts that git
//! lists. Not in that set, so a second name of them is allowed: a file whose listed name is deleted or replaced, a copy in
//! a clone, and a file of a checkout that git does not list.

use std::collections::HashSet;
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use super::{EntryKind, UserEntry, glob_matches, worktrees};

/// The most names that the walk of one entry looks at. A folder of notes holds some thousands, this many take about a
/// second, and a longer walk would hold up each question that meets a file with two names.
pub(super) const MOST: usize = 100_000;

/// A file of the disk.
type File = (u64, u64);

/// The listed files that have more than one name, found once for a question: at the first file of it that has two names
/// itself. An error is the entry whose files cannot all be listed.
#[derive(Default)]
pub(super) struct Second(OnceLock<Result<HashSet<File>, PathBuf>>);

impl Second {
    /// Why PATH is denied as a second name of a file of an entry of USER; none when it is not one.
    pub(super) fn why(
        &self,
        b: &saman::Blocking,
        user: &[UserEntry],
        path: &Path,
    ) -> Option<String> {
        if user.is_empty() {
            return None;
        }
        let meta = eitri::fs::symlink_metadata(b, path).ok()?;
        if !meta.is_file() || meta.nlink() < 2 {
            return None;
        }
        match self.0.get_or_init(|| listed(b, user)) {
            Ok(files) => files
                .contains(&(meta.dev(), meta.ino()))
                .then(|| "personal notes (your deny list)".to_owned()),
            Err(entry) => Some(format!(
                "personal notes (your deny list): this file has a second name, and the files of the entry {} cannot \
                 all be listed (a folder that cannot be read, or more than {MOST} names)",
                entry.display()
            )),
        }
    }
}

/// The files of the entries of USER that have more than one name; an error names the entry that cannot be listed.
fn listed(b: &saman::Blocking, user: &[UserEntry]) -> Result<HashSet<File>, PathBuf> {
    let mut files = HashSet::new();
    for entry in user {
        let pattern = (entry.kind == EntryKind::Glob)
            .then(|| entry.path.file_name())
            .flatten()
            .map(|name| name.to_string_lossy());
        let mut left = MOST;
        let places = std::iter::once(entry.zone().to_path_buf()).chain(worktrees::forms(b, entry));
        for at in places {
            let tops = match &pattern {
                Some(pattern) => glob_matches(b, &at, pattern),
                None => vec![at],
            };
            walk(b, tops, &mut left, &mut files).map_err(|()| entry.path.clone())?;
        }
    }
    Ok(files)
}

/// The files at and below TOPS that have more than one name, into FILES, looking at LEFT names at most. No link is
/// followed: what a link leads to is not in the folder. An error when a name or a folder cannot be read, or at the most.
fn walk(
    b: &saman::Blocking,
    mut tops: Vec<PathBuf>,
    left: &mut usize,
    files: &mut HashSet<File>,
) -> Result<(), ()> {
    while let Some(at) = tops.pop() {
        *left = left.checked_sub(1).ok_or(())?;
        let meta = match eitri::fs::symlink_metadata(b, &at) {
            Ok(meta) => meta,
            Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
                continue;
            }
            Err(_) => return Err(()),
        };
        if meta.is_dir() {
            for entry in eitri::fs::read_dir(b, &at).map_err(drop)? {
                tops.push(entry.map_err(drop)?.path());
            }
        } else if meta.is_file() && meta.nlink() > 1 {
            files.insert((meta.dev(), meta.ino()));
        }
    }
    Ok(())
}
