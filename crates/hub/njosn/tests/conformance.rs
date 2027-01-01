//! The conformance test of the seccomp-listener standard (docs/develop/standards/seccomp-listener.md). The listener is
//! Linux's, and so are the cases.

#[cfg(target_os = "linux")]
#[path = "linux/conformance.rs"]
mod linux;
