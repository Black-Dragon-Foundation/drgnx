//! A module that holds files with texts (`[project_writes.removal]`): a removal outside the one function is a finding.

use std::fs;

fn dispose_at(at: &std::path::Path) -> std::io::Result<()> {
    fs::remove_file(at)
}

fn clear(at: &std::path::Path) -> std::io::Result<()> {
    fs::remove_file(at)
}
