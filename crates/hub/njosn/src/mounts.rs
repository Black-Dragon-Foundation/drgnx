//! The mount table: the job's mounts, each with a class, as the runner built them. The longest mount prefix of a
//! canonical path decides what a read of it means (docs/develop/njosn.md, "Mounts").

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

/// What a mount holds, for the recording.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum MountClass {
    /// The job's slot: a read is an entry against the hub's listing.
    Tree,
    /// `.git` and the borrowed objects: a read is a loss, unless the stage's key holds the commit.
    GitDir,
    /// A declared output (`target`): a read is an input only when the job made it or the preset names it.
    Output,
    /// An artifact, an image or a cache: its key is in the stage's fixed part.
    Artifact,
    /// `/tmp`, `/dev/shm`, a tmpfs home: only the write log applies.
    Scratch,
    /// `/proc`, `/sys`, `/dev`.
    Kernel,
    /// A place a tool looks in and finds nothing (the preset's `probe-roots`): the stat of an absent path is no input,
    /// a file that exists there is an escape.
    Probe,
}

/// The mounts of a job. A path under none of them is an escape (`None`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct MountTable {
    /// Longest first, so the first row that holds a path is the longest.
    rows: Vec<(PathBuf, MountClass)>,
}

impl MountTable {
    pub fn new(mut rows: Vec<(PathBuf, MountClass)>) -> MountTable {
        rows.sort_by(|a, b| {
            b.0.components()
                .count()
                .cmp(&a.0.components().count())
                .then_with(|| a.0.cmp(&b.0))
        });
        MountTable { rows }
    }

    /// The class of `canonical` and the mount that holds it, by the longest prefix of whole components.
    pub fn class_of(&self, canonical: &Path) -> Option<(MountClass, PathBuf)> {
        self.rows
            .iter()
            .find(|(m, _)| canonical.starts_with(m))
            .map(|(m, c)| (*c, m.clone()))
    }

    /// The mounts, longest first.
    pub fn rows(&self) -> &[(PathBuf, MountClass)] {
        &self.rows
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> MountTable {
        MountTable::new(vec![
            ("/dev".into(), MountClass::Kernel),
            ("/work".into(), MountClass::Tree),
            ("/dev/shm".into(), MountClass::Scratch),
            ("/work/target".into(), MountClass::Output),
            ("/work/.git".into(), MountClass::GitDir),
        ])
    }

    #[test]
    fn the_longest_mount_prefix_decides() {
        let t = table();
        let c = |p: &str| {
            t.class_of(Path::new(p))
                .map(|(c, m)| (c, m.display().to_string()))
        };
        assert_eq!(
            c("/work/src/a.rs"),
            Some((MountClass::Tree, "/work".into()))
        );
        assert_eq!(
            c("/work/.git/HEAD"),
            Some((MountClass::GitDir, "/work/.git".into()))
        );
        assert_eq!(
            c("/work/target/debug/x"),
            Some((MountClass::Output, "/work/target".into()))
        );
        assert_eq!(c("/dev/null"), Some((MountClass::Kernel, "/dev".into())));
        assert_eq!(
            c("/dev/shm/x"),
            Some((MountClass::Scratch, "/dev/shm".into()))
        );
        assert_eq!(c("/etc/passwd"), None);
    }

    /// A prefix is a prefix of components, not of characters.
    #[test]
    fn a_name_that_only_starts_like_a_mount_is_not_in_it() {
        let t = table();
        assert_eq!(t.class_of(Path::new("/work2/a")), None);
        assert_eq!(
            t.class_of(Path::new("/work/.github/x")).map(|c| c.0),
            Some(MountClass::Tree)
        );
        assert_eq!(
            t.class_of(Path::new("/work")).map(|c| c.0),
            Some(MountClass::Tree)
        );
    }
}
