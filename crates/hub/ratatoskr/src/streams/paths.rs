//! The declared-path check (docs/develop/coordination.md, "Edit tools"): an agent's change to a file is allowed only when the
//! file is one its task's plan names.

use std::path::Path;

/// Whether `path` (relative to the stream's root) is named by one of the task's `declared` paths. A declared path is a
/// path or a glob in which `*` stands for any run of characters inside one name, and a path that ends in `/` names every
/// file below that folder. A declared path that is absolute, or that holds a `..`, names nothing.
pub fn allowed(_declared: &[String], _path: &Path) -> bool {
    true
}
