//! What is Linux's of the reader: the listener and what it reads of the kernel, and the call table and the filter, whose
//! numbers are Linux's (they are data, and build everywhere).

#[cfg(target_os = "linux")]
pub(crate) mod forward;
#[cfg(target_os = "linux")]
pub(crate) mod listen;
pub mod probe;
#[cfg(target_os = "linux")]
pub(crate) mod procnet;
pub(crate) mod program;
#[cfg(target_os = "linux")]
pub(crate) mod resolve;
pub(crate) mod table;
#[cfg(target_os = "linux")]
pub(crate) mod tasks;
