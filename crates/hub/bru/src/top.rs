//! The top of a checkout: what a stream's paths are from.

use std::path::{Path, PathBuf};

/// The top folder of a checkout: the nearest folder at or above a folder with a `.git`; a folder with no git is its own
/// top. A stream's paths are from here, and a folder that an editor or a session works in can be below it, so only a
/// `Top` is joined with a stream's path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Top(PathBuf);

impl Top {
    /// The top of the checkout that `dir` is in.
    pub fn of(b: &saman::Blocking, dir: &Path) -> Top {
        let top = dir
            .ancestors()
            .find(|a| eitri::fs::symlink_metadata(b, a.join(".git")).is_ok())
            .unwrap_or(dir);
        Top(top.to_path_buf())
    }

    /// The folder itself.
    pub fn dir(&self) -> &Path {
        &self.0
    }

    /// The file at the stream's path `rel`.
    pub fn join(&self, rel: &Path) -> PathBuf {
        self.0.join(rel)
    }

    /// The path of `dir`, a folder of this checkout, from the top: what goes before a path that is from `dir`.
    pub fn prefix_of<'a>(&self, dir: &'a Path) -> &'a Path {
        dir.strip_prefix(&self.0).unwrap_or(Path::new(""))
    }
}
