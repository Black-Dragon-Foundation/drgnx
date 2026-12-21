//! test-pattern: pure (D): the pool key of a job's outputs, the one source of the admission and the launch.

use super::{key_of, keys_of, lock_hash};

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
