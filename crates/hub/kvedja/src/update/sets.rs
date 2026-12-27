//! The backup sets, `<data>/backup/pre-COMMIT/`: each update makes its own. The set under that name is the state directly
//! before the last update to COMMIT; one that was there before gets a number (`pre-COMMIT.1`). Only the clean-up of an
//! update that worked removes a set ([`super::clean`]).

use std::path::{Path, PathBuf};

use super::swap::Layout;

/// The file of a set that names the version it is the way back to.
const FROM: &str = "from";

fn failed(path: &Path, e: &std::io::Error) -> villa::Error {
    villa::Error::io(format!("{}: {e}", path.display()))
}

/// The folder of the set of COMMIT.
pub fn of(layout: &Layout, commit: &str) -> PathBuf {
    layout.backup_root().join(format!("pre-{commit}"))
}

/// The set of COMMIT moved to the first free number, so that its name is free; its new path, or none when there is no set.
pub fn set_aside(
    b: &saman::Blocking,
    layout: &Layout,
    commit: &str,
) -> villa::Result<Option<PathBuf>> {
    let set = of(layout, commit);
    if !eitri::fs::present(b, &set) {
        return Ok(None);
    }
    let mut n = 1;
    let to = loop {
        let to = layout.backup_root().join(format!("pre-{commit}.{n}"));
        if !eitri::fs::present(b, &to) {
            break to;
        }
        n += 1;
    };
    eitri::fs::rename(b, &set, &to).map_err(|e| failed(&set, &e))?;
    Ok(Some(to))
}

/// An update to COMMIT that ended before its swap: its own set gives the name back to EARLIER, the set that it moved aside.
/// That one can be the way back of the version that is current.
pub fn give_back(
    b: &saman::Blocking,
    layout: &Layout,
    commit: &str,
    earlier: Option<&Path>,
) -> villa::Result<()> {
    set_aside(b, layout, commit)?;
    match earlier {
        Some(at) => eitri::fs::rename(b, at, of(layout, commit)).map_err(|e| failed(at, &e)),
        None => Ok(()),
    }
}

/// The set of COMMIT says that it is the way back to the version ID.
pub fn came_from(
    b: &saman::Blocking,
    layout: &Layout,
    commit: &str,
    id: &str,
) -> villa::Result<()> {
    let file = of(layout, commit).join(FROM);
    eitri::fs::write_atomic(b, &file, id).map_err(|e| failed(&file, &e))
}

/// The version that the set of COMMIT is the way back to; none when there is no set, or an older program made it.
pub fn from_of(b: &saman::Blocking, layout: &Layout, commit: &str) -> Option<String> {
    eitri::fs::read_to_string(b, of(layout, commit).join(FROM)).ok()
}
