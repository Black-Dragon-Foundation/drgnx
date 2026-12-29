//! Where a Mac says what is mounted: `mount`'s list.

use super::{Mount, Roots, parse_mount_output};

/// The mounts of this machine; none when `mount` gives no answer.
pub(super) fn mounts(
    _b: &saman::Blocking,
    _rt: &Roots,
    tool: &dyn Fn(&str, &[&str]) -> Option<String>,
) -> Vec<Mount> {
    tool("mount", &[])
        .map(|t| parse_mount_output(&t))
        .unwrap_or_default()
}
