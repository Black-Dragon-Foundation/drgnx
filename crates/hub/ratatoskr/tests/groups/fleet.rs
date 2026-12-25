//! The fleet rows' binary (`cargo test -p ratatoskr --features fleet --test fleet`): each file is a module, its rows `<file>::<test>`; run in the fake fleet's harness with --test-threads=1 (test/runners/README.md; Cargo.toml).
// Linux only: the fake fleet is Linux containers, and its harness uses what only Linux has.
#![cfg(target_os = "linux")]

#[path = "../fleet_fixtures.rs"]
mod fleet_fixtures;
#[path = "../fleet_hub.rs"]
mod fleet_hub;
#[path = "../fleet_keys.rs"]
mod fleet_keys;
#[path = "../fleet_real_path.rs"]
mod fleet_real_path;
#[path = "../fleet_registry.rs"]
mod fleet_registry;
#[path = "../fleet_results.rs"]
mod fleet_results;
#[path = "../support/fleet_root.rs"]
mod fleet_root;
#[path = "../fleet_runners.rs"]
mod fleet_runners;
#[path = "../fleet_sync.rs"]
mod fleet_sync;
#[path = "../support/hub.rs"]
mod support;
#[path = "../term_scope.rs"]
mod term_scope;
