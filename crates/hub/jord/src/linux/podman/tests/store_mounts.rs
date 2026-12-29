//! Which mounts a committed artifact folder may get.

use super::*;

/// [D] The blob store links its files into committed artifact folders (`blobs::share`), so a committed folder
/// holds inodes that other folders hold. That is safe only while no container gets such a folder writable or with a
/// private label (`Z`): every kind of use mounts it `ro,z` or as the lower of the runner's own overlay, and the only `Z`
/// mount of a job is its own output folder.
#[test]
fn no_committed_artifact_reaches_a_container_writable_or_with_a_private_label() {
    let host = "/r/artifacts/p@gate@fetch@k";
    let r = with_runner(|m| {
        m.uses = vec![
            UseMount::Dir {
                host: host.into(),
                name: "a".into(),
            },
            UseMount::At {
                host: host.into(),
                name: "b".into(),
                at: "deps".into(),
            },
            UseMount::Cow {
                host: host.into(),
                name: "c".into(),
                at: None,
                upper: "/r/jobs/j.1/cow/c/upper".into(),
                work: "/r/jobs/j.1/cow/c/work".into(),
            },
        ];
        m.out = Some("/r/jobs/j.1/out".into());
    });
    let a = on_runner(&r, &rcaps()).unwrap();
    // the `cow` use's folder is the lower of the runner's own mount, never a bind of its own
    let of_store: Vec<&String> = a.iter().filter(|s| s.starts_with(host)).collect();
    assert_eq!(of_store.len(), 2, "{a:?}");
    for s in of_store {
        assert_eq!(
            s.rsplit(':').next(),
            Some("ro,z"),
            "a store folder mounted as {s}"
        );
    }
    assert!(
        own_mounts(&r)
            .iter()
            .any(|m| m.lowers == [PathBuf::from(host)]),
        "the cow use's lower: {:?}",
        own_mounts(&r)
    );
}
