//! The fleet rows' binary (`cargo test -p ratatoskr --features fleet --test fleet`): each file is a module, its rows `<file>::<test>`; run in the fake fleet's harness with --test-threads=1 (test/runners/README.md; Cargo.toml).
// Linux only: the fake fleet is Linux containers, and its harness uses what only Linux has.

#[cfg(target_os = "linux")]
#[path = "../fleet_fixtures.rs"]
mod fleet_fixtures;
#[cfg(target_os = "linux")]
#[path = "../fleet_hub.rs"]
mod fleet_hub;
#[cfg(target_os = "linux")]
#[path = "../fleet_keys.rs"]
mod fleet_keys;
#[cfg(target_os = "linux")]
#[path = "../fleet_real_path.rs"]
mod fleet_real_path;
#[cfg(target_os = "linux")]
#[path = "../fleet_registry.rs"]
mod fleet_registry;
#[cfg(target_os = "linux")]
#[path = "../fleet_results.rs"]
mod fleet_results;
#[cfg(target_os = "linux")]
#[path = "../support/fleet_root.rs"]
mod fleet_root;
#[cfg(target_os = "linux")]
#[path = "../fleet_runners.rs"]
mod fleet_runners;
#[cfg(target_os = "linux")]
#[path = "../fleet_sync.rs"]
mod fleet_sync;
#[cfg(target_os = "linux")]
#[path = "../support/hub.rs"]
mod support;
#[cfg(target_os = "linux")]
#[path = "../term_scope.rs"]
mod term_scope;
