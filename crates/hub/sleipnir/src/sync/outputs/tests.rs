//! test-pattern: pure and sandbox (D): which outputs are kept, their key, and what a prune takes.

use std::collections::BTreeSet;
use std::path::Path;

use forseti::disk::policy::DiskPolicy;
use forseti::disk::{ItemKind, ItemState, state_of};
use forseti::phase_row::name;
use forseti::{JobTrust, OutputDecl, Point, Reuse, TrimDecl};

use super::*;
use crate::sync::register::epoch_s;

fn decl(name: &str, mtime: bool) -> OutputDecl {
    OutputDecl {
        name: name.into(),
        path: name.into(),
        point: Point::Env("OUT_DIR".into()),
        mtime,
        reuse: Reuse::Always,
        trim: TrimDecl::default(),
    }
}

fn write(b: &saman::Blocking, dir: &Path, rel: &str, body: &str) {
    let p = dir.join(rel);
    eitri::fs::create_dir_all(b, p.parent().unwrap()).unwrap();
    eitri::replace_file(b, &p, body.as_bytes()).unwrap();
}

// [D] pure (F15): a job whose pooled output trusts mtimes reads its own clone of the source, never the shared slot: two
// folders disagree about a file's time, and one source cannot have both
#[test]
fn a_pooled_mtime_output_needs_its_own_source() {
    let with = |mtime: bool, unpooled: bool| forseti::Derived {
        outputs: vec![decl("target", mtime)],
        unpooled,
        ..Default::default()
    };
    assert!(needs_own_source(&with(true, false), JobTrust::Private));
    assert!(!needs_own_source(&with(false, false), JobTrust::Private));
    assert!(!needs_own_source(&with(true, true), JobTrust::Private));
    assert!(!needs_own_source(
        &forseti::Derived::default(),
        JobTrust::Private
    ));
}

#[test]
fn a_legacy_slot_target_is_registered_idle() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        write(b, root.path(), "slots-target/abc-0/f", "built");
        let mut reg = Register::open(b, root.path()).unwrap();
        let now = epoch_s();
        let ids = register_legacy_targets(b, &mut reg, now).unwrap();
        assert_eq!(ids, ["build:abc-0"]);
        let (item, rel) = reg.get("build:abc-0").expect("registered");
        assert_eq!(item.kind, ItemKind::BuildDir);
        assert_eq!(rel, Path::new("slots-target/abc-0"));
        let none = BTreeSet::new();
        assert_eq!(
            state_of(&item, now, &none, &none, &DiskPolicy::default()),
            ItemState::Evictable,
            "idle: evictable at once"
        );
        // a second call adds nothing
        assert!(
            register_legacy_targets(b, &mut reg, now)
                .unwrap()
                .is_empty()
        );
    })
    .unwrap();
}

#[test]
fn the_lock_hash_follows_the_lock_files_blobs_only() {
    let t1 = vec![
        ("Cargo.lock".to_string(), "b1".to_string()),
        ("a.rs".to_string(), "x".to_string()),
    ];
    let t2 = vec![
        ("Cargo.lock".to_string(), "b1".to_string()),
        ("a.rs".to_string(), "y".to_string()),
    ];
    let t3 = vec![
        ("Cargo.lock".to_string(), "b2".to_string()),
        ("a.rs".to_string(), "x".to_string()),
    ];
    let files = vec!["Cargo.lock".to_string()];
    assert_eq!(
        lock_hash(&files, &t1),
        lock_hash(&files, &t2),
        "other files do not count"
    );
    assert_ne!(
        lock_hash(&files, &t1),
        lock_hash(&files, &t3),
        "a changed lock file does"
    );
}

#[test]
fn a_stage_that_opts_out_or_holds_keys_is_not_pooled() {
    let mut d = forseti::Derived {
        outputs: vec![decl("target", true)],
        ..Default::default()
    };
    assert!(pooled(&d, JobTrust::Private));
    d.unpooled = true;
    assert!(!pooled(&d, JobTrust::Private), "outputs-pool = false");
    d.unpooled = false;
    assert!(
        !pooled(&d, JobTrust::PrivateKeys),
        "a keyed job's outputs are fresh"
    );
    d.outputs.clear();
    assert!(
        !pooled(&d, JobTrust::Private),
        "no declared output, nothing to pool"
    );
}

/// [D] A stage with a network (an entry with `hosts`) leases no pooled output: what it writes is its attempt's own,
/// and nothing of a networked run is kept for another job.
#[test]
fn a_networked_stage_leases_no_pooled_output() {
    let mut d = forseti::Derived {
        outputs: vec![decl("target", true)],
        ..Default::default()
    };
    assert!(pooled(&d, JobTrust::Private));
    d.hosts = vec!["crates.io:443".into()];
    assert!(!pooled(&d, JobTrust::Private));
    assert!(!pooled(&d, JobTrust::Public));
}

/// [D] (the desktop, 2026-12-21: the admission asked a `lock` output's folder with no lock files, the launch with the
/// checkout's, so the admission never saw the busy folder of the real key and the start built a private cold folder) The
/// key of a `lock` output hashes the lock files' blob ids that come with the job, and that one key is what the
/// admission asks and the launch borrows.
#[test]
fn the_key_of_a_lock_output_hashes_the_blob_ids_that_come_with_the_job() {
    let mut spec = crate::serve::tests_spec();
    let files = vec!["Cargo.lock".to_string()];
    spec.derived.outputs = vec![forseti::OutputDecl {
        name: "target".into(),
        path: "target".into(),
        point: forseti::Point::Env("OUT_DIR".into()),
        mtime: true,
        reuse: forseti::Reuse::Lock(files.clone()),
        trim: forseti::TrimDecl::default(),
    }];
    spec.derived.lock_blobs = vec![("Cargo.lock".into(), "0123abcd".into())];
    let keys = keys_of(&spec);
    assert_eq!(keys.len(), 1);
    let want = lock_hash(&files, &spec.derived.lock_blobs);
    assert_ne!(want, lock_hash(&files, &[]), "the blob id is in the hash");
    assert_eq!(keys[0].0.lock.as_deref(), Some(want.as_str()));
    // the checkout's tree holds the same blob id for the file: the launch's key and the admission's are one
    let tree = vec![
        ("src/lib.rs".to_string(), "ffff".to_string()),
        ("Cargo.lock".to_string(), "0123abcd".to_string()),
    ];
    assert_eq!(keys[0].0, key_of(&spec, &spec.derived.outputs[0], &tree));
}

#[test]
fn a_release_has_its_own_phase_row_and_no_merge_row() {
    let lap = stund::Lap::start();
    let rows = release_rows(&lap);
    assert_eq!(
        rows.iter().map(|r| r.phase.as_str()).collect::<Vec<_>>(),
        [name::OUTPUTS_RELEASE]
    );
}

// [D] a unit is named by the key in its file name, or by the bare hash of its folder under a package's folder (cargo's
// per-unit layout). What the job used stays, and so does what carries no key.
#[test]
fn a_prune_takes_the_units_that_the_job_did_not_use() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        for rel in [
            "libold-aaaaaaaaaaaaaaaa.rlib",
            "libnew-bbbbbbbbbbbbbbbb.rlib",
            "libplain.so",
            "pkg/aaaaaaaaaaaaaaaa/out/o",
            "pkg/bbbbbbbbbbbbbbbb/out/o",
        ] {
            write(b, d.path(), rel, "x");
        }
        let key = regex::Regex::new("-[0-9a-f]{16}").unwrap();
        let used = BTreeSet::from(["-bbbbbbbbbbbbbbbb"]);
        let mut seen = 0;
        let mut gone = unused_units(b, d.path(), (&key, &used), 2, &mut seen);
        gone.sort();
        let want = ["libold-aaaaaaaaaaaaaaaa.rlib", "pkg/aaaaaaaaaaaaaaaa"];
        assert_eq!(gone, want.map(|rel| d.path().join(rel)));
        assert_eq!(seen, 4);
    })
    .unwrap();
}
