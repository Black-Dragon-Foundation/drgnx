//! The nested workspaces' lock files: stub.

use std::path::Path;

use super::Finding;
use super::table::Member;

pub fn check(_b: &saman::Blocking, _root: &Path, _separate: &[Member]) -> Vec<Finding> {
    Vec::new()
}
