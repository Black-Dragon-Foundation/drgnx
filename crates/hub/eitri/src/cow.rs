//! Copy-on-write control of one file: NOCOW (`chattr +C`) on btrfs, the flag of a file that is rewritten in place all
//! day (a database that other code can make again). btrfs only: on any other file system, and on macOS, the flag is not
//! set and not asked for, and the answer says so, never an error. A flag set on a file that holds data has no defined
//! effect, so it is only ever set on a file this module's caller has just made empty (`create_new_nocow`).

use std::path::Path;

use crate::FsError;

pub(crate) use crate::platform::cow::set_nocow;

/// Whether the regular file at the absolute path `abs` has NOCOW: `Ok(Some(flag))` on btrfs, `Ok(None)` on a file
/// system that has no such flag (or on macOS). The parent is opened with `open_path` (a link in any component is
/// refused) and the file with `O_NOFOLLOW`. A name that is not there is an `Io` error (`NotFound`).
pub fn nocow_of(abs: &Path) -> Result<Option<bool>, FsError> {
    use crate::Kind;
    use crate::open::{invalid, open_path};
    use rustix::fs::{Mode, OFlags, openat};
    use std::os::fd::AsFd;
    let (Some(parent), Some(name)) = (abs.parent(), abs.file_name()) else {
        return Err(invalid("the path names no file"));
    };
    let parent = open_path(parent, Kind::Dir)?;
    let fd = openat(
        parent.fd.as_fd(),
        name,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::CLOEXEC | OFlags::NOCTTY | OFlags::NONBLOCK,
        Mode::empty(),
    )?;
    crate::platform::cow::nocow_of_fd(fd.as_fd())
}
