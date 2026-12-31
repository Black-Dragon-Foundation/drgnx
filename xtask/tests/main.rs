//! xtask's integration tests, one program (`cargo nextest run -p xtask --test it`; a file's tests are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so xtask and the runner crates its pack tests use link
//! once, not once per file (docs/develop/testing.md, "One test program per crate"; `test_targets.rs` keeps the rule
//! for every package).

mod agent_doors;
mod build_profile;
mod command_name;
mod conformance_script;
mod drgnx_followers;
mod drgnx_pack;
mod drgnx_pack_runner;
mod hub_cap_walker;
mod hub_line_limit;
mod schema_rule;
mod standards;
mod test_targets;
mod wit_check;
