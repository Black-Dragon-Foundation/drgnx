//! test-pattern: sandbox (D) with a property (P): a pool in a temp folder (`saman::entry`), released in an order the test
//! gives; the register's use numbers (not a time, not `meta.json`) decide which folder is newest.

use super::tests::{done, key, pool, staged};
use super::{PoolSlot, Role, best_per_stage, newest_toolchains};
use crate::sync::register::Register;
use proptest::prelude::*;
use std::collections::BTreeSet;

fn on(hex: &str) -> PoolSlot {
    PoolSlot {
        toolchain: format!("sha256:{hex}"),
        ..key(Role::Author, None)
    }
}

// [D] (cache design, P6: "last used" had a second record in `meta.json`) The newest folder of a stage, and the newest
// toolchain of an output, are read from the register's use numbers. A use of the older folder after the newer one's
// release makes the older one the newest: only the register says so.
#[test]
fn the_newest_folder_and_the_newest_toolchain_follow_the_registers_use_number() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 4);
        // two folders of one stage, built at once
        let k = key(Role::Author, None);
        let (first, second) = (
            staged(b, &mut p, &k, "w", "compile"),
            staged(b, &mut p, &k, "w", "compile"),
        );
        let (first_id, second_id) = (first.id.clone(), second.id.clone());
        done(b, &mut p, first, "w");
        done(b, &mut p, second, "w");
        let live: BTreeSet<String> = ["tc1".to_string()].into();
        let ids = [first_id.as_str(), second_id.as_str()];
        let reg = Register::open(b, root.path()).unwrap();
        assert_eq!(
            best_per_stage(root.path(), &reg, ids, &live),
            BTreeSet::from([second_id.clone()]),
            "the folder released last"
        );
        // a use of the first folder, with no write of `meta.json`
        let mut reg = Register::open(b, root.path()).unwrap();
        reg.touch(b, &first_id, 1).unwrap();
        assert_eq!(
            best_per_stage(root.path(), &reg, ids, &live),
            BTreeSet::from([first_id.clone()]),
            "the register's number says the first folder was used last"
        );
        // two toolchains of one output: the toolchain used last (by the register) is the live one
        let (old_hex, new_hex) = ("6a".repeat(32), "c3".repeat(32));
        let dead = staged(b, &mut p, &on(&old_hex), "w", "lint");
        let alive = staged(b, &mut p, &on(&new_hex), "w", "lint");
        let (dead_id, alive_id) = (dead.id.clone(), alive.id.clone());
        done(b, &mut p, dead, "w");
        done(b, &mut p, alive, "w");
        let both = [dead_id.as_str(), alive_id.as_str()];
        let mut reg = Register::open(b, root.path()).unwrap();
        assert_eq!(
            newest_toolchains(&reg, both),
            BTreeSet::from([new_hex.clone()])
        );
        reg.touch(b, &dead_id, 1).unwrap();
        assert_eq!(
            newest_toolchains(&reg, both),
            BTreeSet::from([old_hex]),
            "a use of the old toolchain's folder makes it the newest"
        );
    })
    .unwrap();
}

// [D] (audit C4) A register that an older runner wrote has no use number (`used_seq` is 0 for every entry): the newest
// folder of a stage and the newest toolchain are then read from the entry's last-use time, never from the order of the
// names (the first name won, so the disk guard could take the newest folder of a stage).
#[test]
fn a_register_without_use_numbers_keeps_the_folder_used_last() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 4);
        let k = key(Role::Author, None);
        let (first, second) = (
            staged(b, &mut p, &k, "w", "compile"),
            staged(b, &mut p, &k, "w", "compile"),
        );
        let (first_id, second_id) = (first.id.clone(), second.id.clone());
        done(b, &mut p, first, "w");
        done(b, &mut p, second, "w");
        // the later name was used last
        {
            let mut reg = Register::open(b, root.path()).unwrap();
            reg.touch(b, &first_id, 4_000_000_000).unwrap();
            reg.touch(b, &second_id, 5_000_000_000).unwrap();
        }
        // the file as the older runner wrote it: no use numbers
        let file = root.path().join(crate::sync::register::FILE);
        let text = eitri::read_string(b, &file, eitri::SMALL_FILE).unwrap();
        let mut doc: serde_json::Value = serde_json::from_str(&text).unwrap();
        doc.as_object_mut().unwrap().remove("use_seq");
        for it in doc["items"].as_array_mut().unwrap() {
            it.as_object_mut().unwrap().remove("used_seq");
        }
        eitri::replace_file(b, &file, doc.to_string().as_bytes()).unwrap();
        let reg = Register::open(b, root.path()).unwrap();
        assert_eq!(reg.used_seq(&second_id), 0, "the number is gone");
        let live: BTreeSet<String> = ["tc1".to_string()].into();
        assert_eq!(
            best_per_stage(
                root.path(),
                &reg,
                [first_id.as_str(), second_id.as_str()],
                &live
            ),
            BTreeSet::from([second_id]),
            "the folder used last, not the first name"
        );
    })
    .unwrap();
}

// [D] `meta.json` keeps facts about the content (worktree, stage, share, manifest, times, trim) and no use record: the
// register is the one record of "last used".
#[test]
fn a_released_folders_record_has_no_use_time_and_no_use_number() {
    saman::entry(|b| {
        let root = tempfile::tempdir().unwrap();
        let mut p = pool(b, root.path(), 2);
        let l = staged(b, &mut p, &key(Role::Author, None), "w", "compile");
        let (meta, id) = (l.dir.join("meta.json"), l.id.clone());
        done(b, &mut p, l, "w");
        assert!(
            !eitri::fs::present(b, &meta),
            "no record file in the folder"
        );
        let reg = Register::open(b, root.path()).unwrap();
        let text = serde_json::to_string(&reg.folder(&id).unwrap()).unwrap();
        let v: serde_json::Value = serde_json::from_str(&text).unwrap();
        for gone in ["seq", "last_used"] {
            assert!(v.get(gone).is_none(), "`{gone}` is in the record: {text}");
        }
        assert!(
            v["content"].get("built").is_some(),
            "the content facts stay: {text}"
        );
    })
    .unwrap();
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    // [P] Whatever order three stages' folders are released in, the folder with the highest use number in the register is
    // the one released last, and `newest_toolchains` of its toolchain names it.
    #[test]
    fn the_highest_use_number_is_the_folder_released_last(
        order in Just(vec![0usize, 1, 2]).prop_shuffle(),
    ) {
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let mut p = pool(b, root.path(), 4);
            let k = key(Role::Author, None);
            let mut leases: Vec<Option<super::Lease>> = ["lint", "compile", "suite"]
                .iter()
                .map(|s| Some(staged(b, &mut p, &k, "w", s)))
                .collect();
            let ids: Vec<String> = leases.iter().flatten().map(|l| l.id.clone()).collect();
            for i in &order {
                done(b, &mut p, leases[*i].take().unwrap(), "w");
            }
            let reg = Register::open(b, root.path()).unwrap();
            let top = ids.iter().max_by_key(|id| reg.used_seq(id)).unwrap();
            assert_eq!(top, &ids[*order.last().unwrap()]);
            let seqs: BTreeSet<u64> = ids.iter().map(|id| reg.used_seq(id)).collect();
            assert_eq!(seqs.len(), 3, "each release has its own number");
        })
        .unwrap();
    }
}
