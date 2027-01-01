//! A build with no trace: no task is ever asked.

use super::Trace;

pub const BUILT_IN: bool = false;

pub fn traced<R>(_root: *const (), poll: impl FnOnce() -> R) -> (R, Vec<Trace>) {
    (poll(), Vec::new())
}

pub fn read_tables() {}

pub fn names(_ip: usize) -> Vec<String> {
    Vec::new()
}
