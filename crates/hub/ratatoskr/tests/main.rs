//! The crate's integration tests, one binary (`cargo nextest run -p ratatoskr --test it`; a file's rows are
//! `<file>::<test>`). Each `tests/<name>.rs` is a module below, so the lib links once, not once per file (eleven links of
//! the whole hub at once were the test build's memory peak, A2). Run it with nextest only: each test is a process of its
//! own there, which is what the files that had a binary of their own need (the process-wide virtual clock of the
//! `search_*` files, the fd and /proc counts of the sandbox files, the timing rows' quiet; docs/develop/testing.md).
//! The lanes name rows by filter: `-E 'test(timing::)' --run-ignored only`. Only the fleet files are binaries of their
//! own (`tests/groups/fleet.rs` and three `[[test]]`s, built with `--features fleet`), also in `APART`.

mod agent_tools;
mod agents_hook;
mod agents_setup;
#[cfg(all(target_os = "linux", feature = "test-hooks"))]
mod browser_real;
#[path = "linux/browser_sandboxed.rs"]
mod browser_sandboxed;
mod control;
mod debug_lsp_command;
mod drill_fsync;
mod editor_link;
mod editor_start;
mod editor_timing;
mod embed_serve;
mod fresh_timing;
mod gated;
mod gated_exit;
mod history_eval;
mod hrafn_parse;
#[path = "linux/hrafn_parse_sandbox.rs"]
mod hrafn_parse_sandbox;
mod hub_reads_its_clock;
mod idle_minute;
mod idle_restart;
mod jobs_service;
mod language_server_stand_in;
#[cfg(target_os = "linux")]
mod launch_sandboxed;
mod mac_runner;
mod macos;
mod memory_cli;
mod memory_hook;
mod no_old_history;
mod pair_timing;
mod platform;
mod private_doors;
mod proc_record;
mod question_time;
mod record_folders;
mod runners_orders;
#[cfg(target_os = "linux")]
mod sandbox_check;
#[path = "linux/sandbox_inner.rs"]
mod sandbox_inner;
#[cfg(all(target_os = "linux", feature = "test-hooks"))]
mod sandbox_run;
mod search_deny;
mod search_download;
mod search_eval_sources;
mod search_fingerprint;
mod search_git;
mod search_index;
mod search_prefer;
mod search_process;
mod search_project_end;
mod search_query;
mod search_settings;
mod search_sources;
mod search_state;
mod search_tools;
mod server;
mod services;
mod session_life;
mod skills;
mod stall_file;
mod store_numbers;
mod streams_real_path;
mod support;
mod surface_scan;
mod timing;
mod tool_cost;
mod update;
mod wheel;
mod work_timing;

/// The test files that are binaries of their own: the fleet ones (Cargo.toml says why).
const APART: &[&str] = &[
    "fleet_cloud",
    "fleet_drills",
    "fleet_fixtures",
    "fleet_hub",
    "fleet_keys",
    "fleet_link",
    "fleet_real_path",
    "fleet_registry",
    "fleet_results",
    "fleet_runners",
    "fleet_sync",
    "term_scope",
];

/// `autotests = false` means a file nobody lists never runs, and nothing says so: a new `tests/*.rs` must be a `mod`
/// line above, or (a fleet file) a `[[test]]` in Cargo.toml and a name in `APART`.
#[test]
fn every_test_file_is_a_module_here_or_a_declared_binary() {
    saman::entry(|b| {
    let main = include_str!("main.rs");
    let manifest = include_str!("../Cargo.toml");
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests");
    // the group binaries' roots (tests/groups/*.rs) name their member files by `#[path = "../<file>.rs"]`
    let groups: String = eitri::fs::read_dir(b, dir.join("groups"))
        .unwrap()
        .map(|e| eitri::fs::read_to_string(b, e.unwrap().path()).unwrap())
        .collect();
    let mut unlisted = Vec::new();
    for entry in eitri::fs::read_dir(b, dir).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|e| e != "rs") {
            continue;
        }
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        if name == "main" {
            continue;
        }
        let listed = if APART.contains(&name.as_str()) {
            manifest.contains(&format!("name = \"{name}\""))
                || groups.contains(&format!("../{name}.rs"))
        } else {
            main.lines().any(|l| l.trim() == format!("mod {name};"))
        };
        if !listed {
            unlisted.push(format!("tests/{name}.rs"));
        }
    }
    unlisted.sort();
    assert!(
        unlisted.is_empty(),
        "no `mod` line in tests/main.rs (or no [[test]] or groups/ root for an APART file): {unlisted:?}"
    );
}).unwrap();
}
