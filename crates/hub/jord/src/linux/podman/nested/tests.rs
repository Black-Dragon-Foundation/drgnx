//! test-pattern: pure (D): facts and file texts built in memory.

use super::*;

fn good() -> NestedFacts {
    NestedFacts {
        euid: 1000,
        cgroup2: true,
        max_user_namespaces: 2147483647,
        apparmor_restricts: false,
        sub_ids: 65536,
        kernel: Some((7, 3)),
        owner_off: false,
        overlay: true,
    }
}

// [D] pure: a rootless runner on cgroup v2 with user namespaces, a subuid range and a new kernel offers the feature
#[test]
fn a_runner_with_every_fact_offers_nested_containers() {
    assert_eq!(refusal(&good()), None);
    assert_eq!(fact(&good()), "nested-containers");
}

// [D] pure: each missing fact is its own word, and the first in the order wins
#[test]
fn each_missing_fact_names_its_word() {
    type Set = fn(&mut NestedFacts);
    let cases: [(&str, Set); 9] = [
        ("off", |f| f.owner_off = true),
        ("root", |f| f.euid = 0),
        ("cgroup-v1", |f| f.cgroup2 = false),
        ("userns", |f| f.max_user_namespaces = 0),
        ("apparmor", |f| f.apparmor_restricts = true),
        ("subuid", |f| f.sub_ids = 65535),
        ("kernel", |f| f.kernel = Some((5, 12))),
        ("kernel", |f| f.kernel = None),
        ("overlay", |f| f.overlay = false),
    ];
    for (word, set) in cases {
        let mut f = good();
        set(&mut f);
        assert_eq!(refusal(&f), Some(word), "{f:?}");
        assert_eq!(fact(&f), format!("nested-containers-no:{word}"));
    }
    let mut f = good();
    f.euid = 0;
    f.owner_off = true;
    assert_eq!(refusal(&f), Some("off"));
    f.kernel = Some((5, 13));
    f.owner_off = false;
    assert_eq!(refusal(&f), Some("root"));
}

// [D] pure: only `nested-containers = "off"` under `[features]` turns it off
#[test]
fn the_owner_turns_it_off_only_under_features() {
    assert!(owner_off("[features]\nnested-containers = \"off\"\n"));
    assert!(owner_off(
        "[disk]\nquota_gb = 9\n[features]\n  nested-containers=off\n"
    ));
    assert!(!owner_off("[features]\nnested-containers = \"on\"\n"));
    assert!(!owner_off("[disk]\nnested-containers = \"off\"\n"));
    assert!(!owner_off(""));
}

// [D] pure: the subuid lines of the user by name or by id add up; other users' lines and bad lines count nothing
#[test]
fn the_sub_ids_of_the_user_add_up() {
    let text = "alice:100000:65536\nrunner:165536:1000\n1000:200000:64536\nbob:300000:65536\nrunner:x:5\nrunner:1\n";
    assert_eq!(sub_ids(text, "runner", 1000), 65536);
    assert_eq!(sub_ids(text, "alice", 1001), 65536);
    assert_eq!(sub_ids(text, "carol", 1002), 0);
    assert_eq!(sub_ids("", "runner", 1000), 0);
}

// [D] pure: the kernel release reads as major and minor
#[test]
fn the_kernel_release_reads_as_major_and_minor() {
    assert_eq!(kernel("7.3.6-300.fc45.x86_64"), Some((7, 3)));
    assert_eq!(kernel("5.13.0"), Some((5, 13)));
    assert_eq!(kernel("6.1"), Some((6, 1)));
    assert_eq!(kernel("weird"), None);
    assert_eq!(kernel(""), None);
}
