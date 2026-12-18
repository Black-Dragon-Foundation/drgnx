//! The shapes that the runners layer keeps outside the job tables (audit A3, 2026-12-18: a field that a later build adds
//! without a default makes the next build refuse the rows and files of the one before): a runner's record
//! (`runners.json`, and the record a runner's own folder keeps), a stage's unit-cache config (it rides in a job's pack
//! entry) and a check's reused job end (under a map in the check record). The pinned lists are the fields that a stored
//! value cannot be read without; see `skuld::shape`.
//!
//! test-pattern: pure (D): [`skuld::shape`] reads the type, no file is opened.

use super::checks::JobEnd;
use super::registry::Record;
use super::unitcache::UnitCache;
use runstav::methods::runners::AuditRow;
use skuld::shape::{assert_required, assert_required_with};

/// A key's name is a word of a pattern (`^[A-Za-z_][A-Za-z0-9_]*$`), which no kind of text that the probe tries is.
const KEY_NAME: &[&str] = &["KEY"];

/// A key's audit row (`key_sent` and `key_use` records of the graph, read back by `runners/audit`).
#[test]
fn a_key_audit_row_needs_its_job_key_and_time() {
    assert_required_with::<AuditRow>(
        "key audit row",
        KEY_NAME,
        &["at", "attempt", "job", "key", "kind", "runner"],
    );
}

/// A runner's record in the registry.
#[test]
fn a_runner_record_needs_only_its_host_and_what_it_measured() {
    assert_required::<Record>(
        "runner record",
        &[
            "accept",
            "arch",
            "bundle",
            "cores",
            "disk_free_gb",
            "host",
            "landlock_abi",
            "linger",
            "mem_mib",
            "name",
            "os",
            "podman",
            "prefix",
            "profile",
            "root",
            "trust",
        ],
    );
}

/// A stage's unit-cache config.
#[test]
fn a_unit_cache_config_needs_only_its_listing_and_key() {
    assert_required::<UnitCache>(
        "unit cache",
        &[
            "filtered",
            "list",
            "ok_exits",
            "reader",
            "select_all",
            "template",
            "tree_key",
        ],
    );
}

/// A job's end that a check reuses (under `reused` in the check record).
#[test]
fn a_reused_job_end_needs_only_its_verdict_and_times() {
    assert_required::<JobEnd>(
        "check reused job end",
        &["ended", "machine", "started", "verdict"],
    );
}
