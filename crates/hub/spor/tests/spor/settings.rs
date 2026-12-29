//! Task 13b: a stream's settings live in the stream, one row each, written by the one `transition`.

use super::common::{Author, bus, on, open, take, writer};
use serde_json::json;
use skra::TaskId;
use spor::{CoarseWhy, MergeMode};

#[test]
fn a_stream_setting_survives_a_hub_restart() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let b = bus();
        let mut st = open(b2, d.path(), &b);
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let before = st.version().expect("a version");
        let v = st
            .set_setting(trunk, "editor.tab-width", &json!(2))
            .expect("a setting");
        assert_eq!(v, before + 1, "one commit for one setting");
        drop(st);
        let st = open(b2, d.path(), &b);
        let (version, values) = st.settings(trunk).expect("settings");
        assert_eq!(values, vec![("editor.tab-width".to_string(), json!(2))]);
        assert_eq!(version, v, "read at the store's version");
    })
    .unwrap();
}

#[test]
fn a_forked_stream_starts_with_its_parents_settings() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        st.set_setting(trunk, "editor.tab-width", &json!(8))
            .expect("a setting");
        let before = st.version().expect("a version");
        let fork = st.fork(b, trunk, TaskId(1)).expect("a fork");
        assert_eq!(
            st.version().expect("a version"),
            before + 1,
            "the copy is in the fork's own transaction"
        );
        let (_, values) = st.settings(fork).expect("settings");
        assert_eq!(values, vec![("editor.tab-width".to_string(), json!(8))]);
        st.set_setting(trunk, "editor.tab-width", &json!(4))
            .expect("a later change");
        let (_, values) = st.settings(fork).expect("settings");
        assert_eq!(
            values,
            vec![("editor.tab-width".to_string(), json!(8))],
            "the fork's copy is its own after the fork"
        );
    })
    .unwrap();
}

#[test]
fn a_stream_setting_reaches_the_hubs_merge_mode() {
    saman::entry(|b2| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b2, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let wa = writer(&mut st, "a");
        let mut a = Author::new(wa);
        let (doc, evs) = a.create("big.txt", &"0123456789abcde\n".repeat(64 * 1024));
        take(b2, &mut st, trunk, &evs);
        let fork = st.fork(b2, trunk, TaskId(1)).expect("a fork");
        let wb = writer(&mut st, "b");
        let mut b = Author::new(wb);
        b.see(&evs);
        st.set_setting(trunk, "merge.coarse-above", &json!(1024))
            .expect("a setting");
        let e = a.insert(doc, 0, "TRUNK ");
        take(b2, &mut st, trunk, &[e]);
        let e = b.insert(doc, 5, " FORK");
        take(b2, &mut st, fork, &[e]);
        assert_eq!(
            st.coarse_modes(b2, trunk).expect("modes"),
            vec![(doc, CoarseWhy::AboveSetting { setting: 1024 })],
            "the status names the document and why"
        );
        let r = st.merge(b2, trunk, fork).expect("a merge");
        assert_eq!(
            r.modes,
            vec![(
                doc,
                MergeMode::Lines(CoarseWhy::AboveSetting { setting: 1024 })
            )],
            "the merge follows the stream's own setting"
        );
    })
    .unwrap();
}
