//! Where Linux tells a process's memory.

/// The file of this process's peak resident set (`VmHWM`).
pub const OWN_STATUS: &str = "/proc/self/status";
