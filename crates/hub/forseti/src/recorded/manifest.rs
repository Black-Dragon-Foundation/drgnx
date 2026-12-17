//! The manifest of a recorded unit and its check (recorded keys, design 5.1): what a unit read, made into entries that
//! hold the identity of each read in the tree's listing; and whether the entries hold in another tree
//! ([`TreeIndex::holds`]). Pure over the listing ([`TreeFile`]).

use std::collections::{BTreeMap, BTreeSet};

use sha2::{Digest, Sha256};

use super::{Entry, NoTraceReason, Read, ReadKind};
use crate::cachekey::Feed;
use crate::passkey::TreeFile;

/// The git mode that stands for a directory in a directory's digest.
const DIR_MODE: u32 = 0o040000;

/// What the listing says about one path.
enum Node<'a> {
    File(&'a TreeFile),
    Dir,
    Nothing,
}

/// The tree as a path index: files by path, and the directories that hold a file. Made once for a tree and asked for
/// each manifest that is tried against it.
pub struct TreeIndex<'a> {
    all: &'a [TreeFile],
    files: BTreeMap<&'a str, &'a TreeFile>,
    dirs: BTreeSet<String>,
}

impl<'a> TreeIndex<'a> {
    /// The index of the listing FILES.
    pub fn of(files: &'a [TreeFile]) -> TreeIndex<'a> {
        let mut dirs = BTreeSet::new();
        for t in files {
            let mut p = t.path.as_str();
            while let Some((parent, _)) = p.rsplit_once('/') {
                if !dirs.insert(parent.to_string()) {
                    break;
                }
                p = parent;
            }
        }
        TreeIndex {
            all: files,
            files: files.iter().map(|t| (t.path.as_str(), t)).collect(),
            dirs,
        }
    }

    /// Whether every entry holds in the tree: the same mode and blob, the same directory digest, a directory that is
    /// still one, a path that is still absent.
    pub fn holds(&self, entries: &[Entry]) -> bool {
        entries.iter().all(|e| match e {
            Entry::File { path, mode, blob } => matches!(
                self.node(path),
                Node::File(t) if t.mode == Some(*mode) && &t.blob == blob
            ),
            Entry::Dir { path, digest } => {
                matches!(self.node(path), Node::Dir) && &dir_digest(path, self.all) == digest
            }
            Entry::IsDir { path } => matches!(self.node(path), Node::Dir),
            Entry::Absent { path } => matches!(self.node(path), Node::Nothing),
        })
    }

    /// The digest of the names and modes directly under PATH, as [`dir_digest`] gives it for the listing (STUB).
    pub fn dir_digest(&self, _path: &str) -> String {
        String::new()
    }

    fn node(&self, path: &str) -> Node<'_> {
        if let Some(t) = self.files.get(path) {
            Node::File(t)
        } else if path.is_empty() || path == "." || self.dirs.contains(path.trim_end_matches('/')) {
            Node::Dir
        } else {
            Node::Nothing
        }
    }
}

/// The digest of the names and modes directly under PATH (a hex SHA-256): a new, removed or re-moded file in the
/// directory moves it. A subdirectory counts by its name.
pub fn dir_digest(path: &str, files: &[TreeFile]) -> String {
    let prefix = match path {
        "" | "." => String::new(),
        p => format!("{}/", p.trim_end_matches('/')),
    };
    let mut children: BTreeMap<&str, u32> = BTreeMap::new();
    for t in files {
        let Some(rest) = t.path.strip_prefix(prefix.as_str()) else {
            continue;
        };
        match rest.split_once('/') {
            Some((dir, _)) => {
                children.insert(dir, DIR_MODE);
            }
            None => {
                children.insert(rest, t.mode.unwrap_or(0));
            }
        }
    }
    let mut f = Feed(Sha256::new());
    f.str("dir-v1");
    f.0.update((children.len() as u64).to_le_bytes());
    for (name, mode) in children {
        f.str(name);
        f.0.update(mode.to_le_bytes());
    }
    f.0.finalize().iter().map(|b| format!("{b:02x}")).collect()
}

/// The manifest entries of READS in the tree FILES, sorted and without repeats. A read of a path that the listing does
/// not hold is `Absent` (also a path that the job made later: the fact at the start is what counts). A listing with a
/// row that has no mode is the old format: no manifest.
pub fn entries(reads: &[Read], files: &[TreeFile]) -> Result<Vec<Entry>, NoTraceReason> {
    if files.iter().any(|t| t.mode.is_none()) {
        return Err(NoTraceReason::OldListing);
    }
    let index = TreeIndex::of(files);
    let mut out = BTreeSet::new();
    for r in reads {
        let path = r.path.clone();
        out.insert(match (index.node(&r.path), r.kind) {
            (Node::File(t), _) => Entry::File {
                path,
                mode: t.mode.unwrap_or(0),
                blob: t.blob.clone(),
            },
            (Node::Dir, ReadKind::List) => Entry::Dir {
                digest: dir_digest(&r.path, files),
                path,
            },
            (Node::Dir, _) => Entry::IsDir { path },
            (Node::Nothing, _) => Entry::Absent { path },
        });
    }
    Ok(out.into_iter().collect())
}

#[cfg(test)]
mod tests {
    mod rk;
}
