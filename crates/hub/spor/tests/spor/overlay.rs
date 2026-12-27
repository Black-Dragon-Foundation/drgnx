//! Task 9 (agent workbench): a session's overlay is a fork with one state row; a restart keeps it and its token.

use super::common::{Author, bus, on, open, take, text_of, writer};
use spor::overlay::{OverlayEvent, OverlayState};

#[test]
fn an_overlay_and_its_token_survive_a_hub_restart() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let (s, other) = {
            let mut st = open(b, d.path(), &bus());
            st.trunk(&on("main")).expect("a trunk");
            let s = st
                .overlay_open(b, "ext:claude:1-ab", "/w", &on("main"))
                .expect("an overlay");
            // the same key and worktree is the same overlay
            assert_eq!(
                st.overlay_open(b, "ext:claude:1-ab", "/w", &on("main"))
                    .unwrap(),
                s
            );
            assert_eq!(st.overlay_of("ext:claude:1-ab", "/w").unwrap(), Some(s));
            // another session has another one
            let other = st
                .overlay_open(b, "ext:claude:2-cd", "/w", &on("main"))
                .expect("an overlay");
            assert_ne!(other, s);
            assert_eq!(st.overlay_state(s).unwrap(), OverlayState::Empty);
            st.overlay_event(
                s,
                &OverlayEvent::Changed {
                    paths: vec![("a.rs".into(), "h1".into())],
                },
            )
            .expect("changed");
            let checked = st
                .overlay_event(
                    s,
                    &OverlayEvent::Checked {
                        token: "tok".into(),
                        at: 7,
                        paths: vec!["a.rs".into()],
                    },
                )
                .expect("checked");
            assert!(
                matches!(checked, OverlayState::Checked { .. }),
                "{checked:?}"
            );
            (s, other)
        };
        // the hub starts again
        let mut st = open(b, d.path(), &bus());
        match st.overlay_state(s).expect("a state") {
            OverlayState::Checked { base, tokens } => {
                assert!(tokens.contains_key("tok"), "{tokens:?}");
                assert_eq!(base.get("a.rs").map(String::as_str), Some("h1"));
            }
            other => panic!("the restart lost the state: {other:?}"),
        }
        let all = st.overlays().expect("the list");
        assert_eq!(all.len(), 2, "{all:?}");
        assert!(all.iter().any(|(id, ..)| *id == other));
        // a refused event changes nothing and says why
        assert!(
            st.overlay_event(s, &OverlayEvent::DiskDiffers { files: Vec::new() })
                .is_err()
        );
        st.overlay_event(s, &OverlayEvent::Discarded)
            .expect("a discard");
        assert_eq!(
            st.overlay_of("ext:claude:1-ab", "/w").unwrap(),
            None,
            "an ended overlay is not found"
        );
        assert_ne!(
            st.overlay_open(b, "ext:claude:1-ab", "/w", &on("main"))
                .unwrap(),
            s,
            "a key with an ended overlay starts a new one"
        );
    })
    .unwrap();
}

#[test]
fn a_session_reads_its_fork_and_another_session_reads_the_disk() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let w = writer(&mut st, "disk");
        let mut disk = Author::new(w);
        let (_, evs) = disk.create("a.rs", "on disk\n");
        take(b, &mut st, trunk, &evs);
        let mine = st
            .overlay_open(b, "me", "/w", &on("main"))
            .expect("an overlay");
        let theirs = st
            .overlay_open(b, "you", "/w", &on("main"))
            .expect("an overlay");
        // the fork starts as the trunk is
        assert_eq!(text_of(b, &mut st, mine, "a.rs"), "on disk\n");
        let w2 = writer(&mut st, "session");
        let mut me = Author::new(w2);
        let doc = *st
            .paths(b, mine)
            .expect("paths")
            .get(std::path::Path::new("a.rs"))
            .expect("the file is in the fork");
        me.see(&evs);
        let ev = me.insert(doc, 0, "mine ");
        take(b, &mut st, mine, &[ev]);
        assert_eq!(text_of(b, &mut st, mine, "a.rs"), "mine on disk\n");
        assert_eq!(text_of(b, &mut st, theirs, "a.rs"), "on disk\n");
        assert_eq!(text_of(b, &mut st, trunk, "a.rs"), "on disk\n");
    })
    .unwrap();
}
