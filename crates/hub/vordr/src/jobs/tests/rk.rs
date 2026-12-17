//! Recorded keys, phase 1: the pack's format version (the hub reads the present format and the one before it).

use super::*;

fn pack(first: &str) -> String {
    format!("{first}\nproject = \"p\"\n\n[[stage]]\nname = \"s\"\nhost = true\nrun = [\"true\"]\n")
}

// [D] pure: formats 1 and 2 both load
#[test]
fn a_version_1_and_a_version_2_pack_both_load() {
    for v in [1, 2] {
        let p = load(&pack(&format!("jobs = {v}")), "jobs.toml").unwrap();
        assert_eq!(p.version, v);
    }
}

// [D] pure: a newer format is refused by name, with the way out; never `unknown key`
#[test]
fn a_version_3_pack_names_the_hub_it_needs() {
    let e = lint(&pack("jobs = 3"), "jobs.toml");
    assert_eq!(e.len(), 1);
    assert!(
        e[0].msg.contains("needs format 3")
            && e[0].msg.contains("formats 1 and 2")
            && e[0].msg.contains("ratatoskr update"),
        "{}",
        e[0].msg
    );
}

// [D] pure: a missing or a zero version keeps the old message
#[test]
fn a_pack_without_a_version_is_refused() {
    for first in ["", "jobs = 0"] {
        let e = lint(&pack(first), "jobs.toml");
        assert!(
            e.iter().any(|x| x.msg.contains("is the pack's first line")),
            "{first}: {e:?}"
        );
    }
}
