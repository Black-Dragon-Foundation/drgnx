//! What the operating system names (`docs/develop/standards/platform.md`).

/// The folders that the system itself owns: no trace keeps a path under them.
pub(crate) const SYSTEM_TREES: &[&str] = &["/usr", "/etc", "/proc", "/sys", "/dev"];

/// A file of the kernel's own tree, for the test of [`SYSTEM_TREES`].
#[cfg(test)]
pub(crate) const OWN_STATUS: &str = "/proc/self/status";
