//! Backup before change (design §4.4): `VACUUM INTO` a temporary name, `integrity_check`, `fsync`, rename; and restore.

use super::{Install, Schema};
use crate::{Connection, Result};
use std::path::{Path, PathBuf};

/// A snapshot of a store file made before it was changed.
#[derive(Clone, Debug, PartialEq)]
pub struct Backup {
    pub path: PathBuf,
    pub bytes: u64,
    /// The schema number the file had.
    pub from: u32,
}

/// Snapshot the file at PATH, read through CONN, into `<backup_root>/pre-<commit>/<path under the data or state root>`.
/// A snapshot already there for this commit is kept: one per install.
pub fn backup(_conn: &Connection, _s: &Schema, _path: &Path, _install: &Install) -> Result<Backup> {
    Err(crate::Error::Closed)
}

/// Put the snapshot BACKUP in place of the live file LIVE. The caller holds the hub's lock (no hub runs). The live file's
/// `-wal` and `-shm` go first: an old WAL on a restored file corrupts it.
pub fn restore(_backup: &Path, _live: &Path) -> Result<()> {
    Err(crate::Error::Closed)
}

/// Delete the temporary files that an earlier run left under BACKUP_ROOT; how many.
pub fn sweep(_backup_root: &Path) -> Result<u32> {
    Ok(0)
}
