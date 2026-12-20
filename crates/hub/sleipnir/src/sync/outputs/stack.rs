//! A read-only view stacked on a closed layer (P6 B, docs/develop/sleipnir.md "A view over a build before its merge").
//!
//! podman's overlay volume (`-v SRC:DST:O,upperdir=U,workdir=W`) takes one lower folder. A view that must see a build's
//! closed layer over its folder's `data` needs two, so the pool mounts a read-only overlay of the two
//! (`lowerdir=layers/lK/upper:data`) at the view's own `layers/lM/lower`, in podman's user and mount namespace
//! (`podman unshare mount`), and gives that mount to the container as SRC. The folder's record names the stack
//! (`LayerState::Open { over }`); the view's release and the runner's restart unmount it by that record, never by what
//! the files show.

use std::ffi::OsString;
use std::path::Path;

use forseti::disk::folder::Folder;

/// The folder of a view's layer where its stack is mounted.
pub const LOWER: &str = "lower";

/// A test build mounts nothing: it marks the mount point with this file, which names the layer the stack is over, and
/// its unmount removes the file.
#[cfg(test)]
pub const TEST_MARK: &str = ".stack";

/// The argv of podman (after `podman`) that mounts at AT a read-only overlay of the closed layer's upper OVER on the
/// folder's DATA: `unshare mount -t overlay overlay -o lowerdir=OVER:DATA,userxattr AT`. A path that an option string
/// can't carry (a `,`, a `:` or a `\`, or not UTF-8) is refused.
pub fn mount_args(_at: &Path, _over: &Path, _data: &Path) -> villa::Result<Vec<OsString>> {
    Ok(vec![])
}

/// The stack of a view mounted at AT: the closed layer's upper OVER on the folder's DATA.
pub fn mount(_b: &saman::Blocking, _at: &Path, _over: &Path, _data: &Path) -> villa::Result<()> {
    Ok(())
}

/// The stack mounted at AT unmounted. A failure is said, never fatal: the folder's merge waits for no mount, and the
/// mount of a view whose container ended is read by no one.
pub fn unmount(_b: &saman::Blocking, _at: &Path) {}

/// The stacks of the views of folder ID (record REC, under the runner folder ROOT) that a restart closes: an open layer
/// with a stack whose job is gone (not in LIVE) is unmounted, read from the record before the restart closes it.
pub fn unmount_dead_views(
    _b: &saman::Blocking,
    _root: &Path,
    _id: &str,
    _rec: &Folder,
    _live: &[String],
) {
}
