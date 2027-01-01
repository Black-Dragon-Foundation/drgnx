//! What the reader must not do, on a real kernel: the cases are Linux's.

#[cfg(target_os = "linux")]
#[path = "linux/red.rs"]
mod linux;
