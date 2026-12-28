//! A module that holds files with texts (`[project_writes.removal]`): a removal outside the one function is a finding.

use std::fs;

fn dispose_at(at: &std::path::Path) -> std::io::Result<()> {
    fs::remove_file(at)
}

fn clear(at: &std::path::Path) -> std::io::Result<()> {
    fs::remove_file(at)
}

fn aliased(at: &std::path::Path) -> std::io::Result<()> {
    use std::fs::remove_file as rm;
    rm(at)
}

fn as_a_value(all: &[std::path::PathBuf]) -> std::io::Result<()> {
    all.iter().try_for_each(std::fs::remove_file)
}

fn by_the_crate(at: &std::path::Path) -> std::io::Result<()> {
    crate::fs::remove_file(at)
}

fn renames(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    fs::rename(from, to)
}

fn keep(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    fs::rename(from, to)
}
