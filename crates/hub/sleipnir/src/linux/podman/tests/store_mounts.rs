//! Which mounts a committed artifact folder may get.

use super::*;

/// [D] The blob store links its files into committed artifact folders (`blobs::share`), so a committed folder
/// holds inodes that other folders hold. That is safe only while no container gets such a folder writable or with a
/// private label (`Z`): every kind of use mounts it `ro,z` or as an overlay lower layer (`O`), and the only `Z`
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
    let of_store: Vec<&String> = a.iter().filter(|s| s.starts_with(host)).collect();
    assert_eq!(of_store.len(), 3, "{a:?}");
    for s in of_store {
        let opts = s.rsplit(':').next().unwrap_or("");
        let first = s.split(',').next().unwrap_or("");
        let ro_z = opts == "ro,z";
        let overlay = first.ends_with(":O");
        assert!(ro_z || overlay, "a store folder mounted as {s}");
        assert!(
            !s.contains(":rw") && !s.contains(",Z") && !s.contains(":Z"),
            "{s}"
        );
    }
}
