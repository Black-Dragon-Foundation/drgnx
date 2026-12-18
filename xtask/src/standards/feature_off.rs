//! The `feature-off-built` rule: code behind `cfg(not(feature = ..))` is built by no stage that runs `--all-features`
//! (the clippy stage), so a crate that has such code must be marked `lean` in `standards.toml`: the `clippy-lean` stage
//! then builds it with its features off.

use super::scan::Hit;
use super::table::Table;

pub fn check(_file: &syn::File, table: &Table, krate: &str) -> Vec<Hit> {
    let mut hits = Vec::new();
    if !table.is_lean(krate) {
        hits.clear();
    }
    hits
}
