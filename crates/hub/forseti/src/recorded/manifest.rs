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
    files: BTreeMap<&'a str, &'a TreeFile>,
    dirs: BTreeSet<String>,
    /// For each directory (the root is `""`): the names directly under it with their modes, so that a directory's digest
    /// is made without a scan of the listing.
    children: BTreeMap<&'a str, BTreeMap<&'a str, u32>>,
    /// A row has no mode: the listing is in the old format, which makes no entries.
    old_listing: bool,
}

impl<'a> TreeIndex<'a> {
    /// The index of the listing FILES.
    pub fn of(files: &'a [TreeFile]) -> TreeIndex<'a> {
        let mut dirs = BTreeSet::new();
        let mut children: BTreeMap<&'a str, BTreeMap<&'a str, u32>> = BTreeMap::new();
        for t in files {
            let (parent, name) = t.path.rsplit_once('/').unwrap_or(("", t.path.as_str()));
            children
                .entry(parent)
                .or_default()
                .insert(name, t.mode.unwrap_or(0));
            let mut d = parent;
            while !d.is_empty() && dirs.insert(d.to_string()) {
                let (up, base) = d.rsplit_once('/').unwrap_or(("", d));
                children.entry(up).or_default().insert(base, DIR_MODE);
                d = up;
            }
        }
        TreeIndex {
            files: files.iter().map(|t| (t.path.as_str(), t)).collect(),
            dirs,
            children,
            old_listing: files.iter().any(|t| t.mode.is_none()),
        }
    }

    /// The blob of the file at PATH; none for a path the listing does not hold as a file.
    pub fn blob(&self, path: &str) -> Option<&'a str> {
        self.files.get(path).map(|t| t.blob.as_str())
    }

    /// The digest of the names and modes directly under PATH ([`dir_digest`], without a scan of the listing).
    pub fn dir_digest(&self, path: &str) -> String {
        let key = match path {
            "." => "",
            p => p.trim_end_matches('/'),
        };
        self.children
            .get(key)
            .map_or_else(|| digest_of(&BTreeMap::new()), digest_of)
    }

    /// The manifest entries of READS in this tree, sorted and without repeats (see [`entries`]).
    pub fn entries(&self, reads: &[Read]) -> Result<Vec<Entry>, NoTraceReason> {
        if self.old_listing {
            return Err(NoTraceReason::OldListing);
        }
        let mut out = BTreeSet::new();
        for r in reads {
            let path = r.path.clone();
            out.insert(match (self.node(&r.path), r.kind) {
                (Node::File(t), _) => Entry::File {
                    path,
                    mode: t.mode.unwrap_or(0),
                    blob: t.blob.clone(),
                },
                (Node::Dir, ReadKind::List) => Entry::Dir {
                    digest: self.dir_digest(&r.path),
                    path,
                },
                (Node::Dir, _) => Entry::IsDir { path },
                (Node::Nothing, _) => Entry::Absent { path },
            });
        }
        Ok(out.into_iter().collect())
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
                matches!(self.node(path), Node::Dir) && &self.dir_digest(path) == digest
            }
            Entry::IsDir { path } => matches!(self.node(path), Node::Dir),
            Entry::Absent { path } => matches!(self.node(path), Node::Nothing),
        })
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
    TreeIndex::of(files).dir_digest(path)
}

/// The digest of a directory's children (name to mode).
fn digest_of(children: &BTreeMap<&str, u32>) -> String {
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
    TreeIndex::of(files).entries(reads)
}

#[cfg(test)]
mod tests {
    mod rk;
}
