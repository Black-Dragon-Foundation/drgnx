//! A stream's files written to a folder.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use skra::{Op, StreamId, Version};
use spor::Store;

use crate::{io_err, plain};

/// What a materialise did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Written {
    /// Files written (those whose bytes differed).
    pub files: u32,
    /// Files removed (documents the stream removed or renamed).
    pub removed: u32,
    /// The stream's version the folder holds now.
    pub at: Version,
    /// The files that were left as they were on disk: the store does not know their text.
    pub unknown: Vec<PathBuf>,
}

/// The file at `abs`, or none when there is none.
fn current(b2: &saman::Blocking, abs: &Path) -> villa::Result<Option<Vec<u8>>> {
    match eitri::fs::read(b2, abs) {
        Ok(b) => Ok(Some(b)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(io_err("reading a file failed")(e)),
    }
}

/// Writes the files of stream `s` under `root`: only those whose bytes differ, each through a temporary file and a
/// rename. The files of documents that the stream removed or renamed go. Run again, it writes nothing.
///
/// Only tests can call it (feature `test-hooks`): a private file that was renamed or removed is not handled in all
/// cases.
#[cfg(any(test, feature = "test-hooks"))]
pub fn materialise(
    b: &saman::Blocking,
    st: &mut Store,
    s: StreamId,
    root: &Path,
) -> villa::Result<Written> {
    let at = st.stream_version(b, s)?;
    let spor::Walk {
        files: known,
        left_out,
    } = st.walk(b, s)?;
    let mut files = 0;
    for path in known.keys() {
        plain(path)?;
        let bytes = st
            .text(b, s, path)?
            .ok_or_else(|| villa::Error::internal("a listed path has no document"))?;
        let abs = root.join(path);
        if current(b, &abs)?.as_deref() == Some(bytes.as_slice()) {
            continue;
        }
        if let Some(parent) = abs.parent() {
            eitri::fs::create_dir_all(b, parent).map_err(io_err("making a folder failed"))?;
        }
        eitri::fs::write(b, &abs, &bytes).map_err(io_err("writing a file failed"))?;
        files += 1;
    }
    // every path a document of this stream ever had, less the live ones
    let mut ever: BTreeSet<PathBuf> = BTreeSet::new();
    for ev in st.events(b, s, None, &Version::default())? {
        match ev.op {
            Op::Create { path, .. } => {
                ever.insert(path);
            }
            Op::Rename { from, to } => {
                ever.insert(from);
                ever.insert(to);
            }
            _ => {}
        }
    }
    let mut removed = 0;
    let live_paths: BTreeSet<PathBuf> = known.keys().chain(left_out.keys()).cloned().collect();
    for path in ever.difference(&live_paths) {
        plain(path)?;
        let abs = root.join(path);
        if current(b, &abs)?.is_some() {
            eitri::fs::remove_file(b, &abs).map_err(io_err("removing a file failed"))?;
            removed += 1;
        }
    }
    Ok(Written {
        files,
        removed,
        at,
        unknown: left_out.into_keys().collect(),
    })
}
