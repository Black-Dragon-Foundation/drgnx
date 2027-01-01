//! The start of a child that does not fork this process, where a system has one.

use std::io;

use crate::native::Started;
use crate::spawn::{Moved, Opts, Spec};

/// The child started with no fork of this process (`posix_spawn`, Linux with glibc). AFTER_MOVE comes back where the
/// fork starts the child: other systems, musl (no `addclosefrom_np`) and a seccomp filter (`Opts::deny_syscall`).
#[cfg(all(target_os = "linux", not(target_env = "musl")))]
pub(crate) fn unforked<F: FnOnce(&mut Moved)>(
    b: &saman::Blocking,
    spec: &Spec,
    opts: &Opts,
    after_move: F,
) -> Result<io::Result<Started>, F> {
    match opts.deny_syscall {
        None => Ok(crate::native::start(b, spec, opts, after_move)),
        Some(_) => Err(after_move),
    }
}

#[cfg(not(all(target_os = "linux", not(target_env = "musl"))))]
pub(crate) fn unforked<F: FnOnce(&mut Moved)>(
    _b: &saman::Blocking,
    _spec: &Spec,
    _opts: &Opts,
    after_move: F,
) -> Result<io::Result<Started>, F> {
    Err(after_move)
}
