//! macOS has no `/proc`: its exec closes the pipe when the new image is there.

pub(super) fn wait_for_new_image(_b: &saman::Blocking, _pid: u32) {}
