//! Task 13: a command with a request key is done once, and a notice is one effect.

use super::common::{bus, on, open};
use skra::{StreamId, TaskId};
use spor::{CloseWhy, StreamState};

#[test]
fn a_fork_with_the_same_request_is_one_stream_and_gives_its_first_outcome() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        assert_eq!(
            st.request("agent-1", "r1").expect("a request"),
            None,
            "a new key is not kept yet"
        );
        let fork = st.fork(b, trunk, TaskId(7)).expect("a fork");
        let version = st.version().expect("a version");
        let kept = st
            .request("agent-1", "r1")
            .expect("a request")
            .expect("the key was kept with the fork");
        assert_eq!(
            kept.stream, fork,
            "the kept outcome names the stream the fork made"
        );
        assert!(matches!(kept.state, StreamState::Open { .. }));
        assert_eq!(
            st.version().expect("a version"),
            version,
            "asking again commits nothing"
        );
        assert_eq!(
            st.request("agent-2", "r1").expect("a request"),
            None,
            "the key is the actor's own"
        );
        st.disarm();
        assert!(
            st.stream(StreamId(fork.0 + 1)).is_err(),
            "no second stream was made"
        );
    })
    .unwrap();
}

// hub supervisor design S4: the retention drops the old kept outcomes; the command is then new again
#[test]
fn a_table_at_its_bound_loses_only_its_oldest_unprotected_rows() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        assert_eq!(st.request("agent-1", "r1").expect("a request"), None);
        st.fork(b, trunk, TaskId(7)).expect("a fork");
        assert!(st.request("agent-1", "r1").expect("a request").is_some());
        st.disarm();
        let (_outbox, req) = st.retain(0, i64::MAX as u64).expect("the retention");
        assert_eq!(req, 1, "the kept outcome went");
        assert_eq!(
            st.request("agent-1", "r1").expect("a request"),
            None,
            "the key is new again"
        );
        st.disarm();
    })
    .unwrap();
}

#[test]
fn a_close_with_a_request_key_keeps_the_closed_state() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        let fork = st.fork(b, trunk, TaskId(1)).expect("a fork");
        assert_eq!(st.request("u", "close-1").expect("a request"), None);
        st.close(fork, CloseWhy::User).expect("a close");
        let kept = st
            .request("u", "close-1")
            .expect("a request")
            .expect("kept");
        assert_eq!(
            kept.state,
            StreamState::Closed {
                why: CloseWhy::User
            }
        );
        assert_eq!(kept.stream, fork);
    })
    .unwrap();
}

#[test]
fn a_notice_is_one_effect_until_it_is_taken() {
    saman::entry(|b| {
        let d = tempfile::tempdir().expect("a folder");
        let mut st = open(b, d.path(), &bus());
        let trunk = st.trunk(&on("main")).expect("a trunk");
        st.notice(
            trunk,
            "outside-write:agent-1:a.txt",
            "agent-1 wrote a.txt outside its paths",
        )
        .expect("a notice");
        st.notice(
            trunk,
            "outside-write:agent-1:a.txt",
            "agent-1 wrote a.txt outside its paths",
        )
        .expect("the same notice again");
        let rows: Vec<_> = st
            .effects()
            .expect("effects")
            .into_iter()
            .filter(|e| e.kind == "notice" && e.payload.contains("outside-write:agent-1:a.txt"))
            .collect();
        assert_eq!(rows.len(), 1, "one row for one key");
    })
    .unwrap();
}
