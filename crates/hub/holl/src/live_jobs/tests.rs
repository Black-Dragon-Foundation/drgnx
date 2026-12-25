use super::*;
use leidangr::port::live::SessionJobs;

fn job(id: &str) -> LiveJob {
    LiveJob {
        id: id.into(),
        label: id.into(),
        started: 1.0,
        at: "here".into(),
    }
}

fn set(generation: u64, whole: bool, sessions: &[(&str, &[&str])]) -> Set {
    Set {
        generation,
        whole,
        down: false,
        sessions: sessions
            .iter()
            .map(|(sid, jobs)| SessionJobs {
                session: (*sid).into(),
                jobs: jobs.iter().map(|j| job(j)).collect(),
            })
            .collect(),
    }
}

fn ids(live: &LiveJobs, sid: &str) -> Vec<String> {
    live.jobs(sid).into_iter().map(|j| j.id).collect()
}

#[test]
fn a_new_link_replaces_the_whole_set_in_one_step() {
    let live = LiveJobs::new();
    live.linked();
    live.set(set(3, true, &[("a", &["1"]), ("b", &["2"])]));
    live.set(set(4, false, &[("a", &["1", "3"])]));
    assert_eq!(ids(&live, "a"), ["1", "3"]);
    assert_eq!(ids(&live, "b"), ["2"]);
    live.lost();
    live.linked();
    // the old set stays until the new one is whole
    assert_eq!(ids(&live, "b"), ["2"]);
    live.set(set(1, true, &[("a", &["3"])]));
    assert_eq!(ids(&live, "a"), ["3"]);
    assert_eq!(ids(&live, "b"), Vec::<String>::new());
}

#[test]
fn with_the_service_away_the_last_set_stays_and_a_decision_takes_it_as_jobs() {
    let live = LiveJobs::new();
    assert!(live.away(), "no set yet");
    assert!(live.has_jobs("a"));
    live.linked();
    live.set(set(1, true, &[("a", &["1"])]));
    assert!(!live.away());
    assert!(live.has_jobs("a"));
    assert!(!live.has_jobs("b"));
    live.lost();
    assert!(live.away());
    assert_eq!(ids(&live, "a"), ["1"]);
    assert!(live.has_jobs("b"), "away: no session is taken as idle");
    // a new process has not said its set yet
    live.linked();
    assert!(live.away());
}

#[test]
fn a_new_link_is_a_gap_in_the_ends() {
    let live = LiveJobs::new();
    let mut ends = live.ends();
    live.linked();
    assert!(ends.try_recv().is_err(), "the service takes no call yet");
    live.gap();
    assert!(matches!(ends.try_recv(), Ok(Told::Gap)));
}

#[cfg(feature = "test-hooks")]
#[test]
fn a_wait_for_a_generation_ends_when_the_set_holds_it() {
    crate::clock::on_virtual(async {
        let live = LiveJobs::new();
        live.linked();
        live.set(set(1, true, &[]));
        let mut wait = std::pin::pin!(live.reached(2));
        tokio::select! {
            biased;
            () = &mut wait => panic!("the set holds 1 only"),
            () = std::future::ready(()) => {}
        }
        live.set(set(2, false, &[("a", &["1"])]));
        wait.await;
        assert_eq!(ids(&live, "a"), ["1"]);
    });
}

#[cfg(feature = "test-hooks")]
#[test]
fn with_a_state_known_to_be_down_each_session_is_free_and_a_wait_ends() {
    crate::clock::on_virtual(async {
        let live = LiveJobs::new();
        let within = std::time::Duration::from_secs(1);
        live.linked();
        live.set(set(1, true, &[("a", &["1"])]));
        live.lost();
        assert!(live.has_jobs("a"), "away for a short time: as last known");
        // the hub's supervisor gave the service up
        live.service_down(true);
        assert!(!live.has_jobs("a") && !live.has_jobs("b"), "down for good");
        let waited = crate::clock::timeout(within, live.reached(0)).await;
        assert!(waited.is_ok(), "a wait for a service that is down");
        // the user starts it again
        live.service_down(false);
        assert!(live.has_jobs("b"));
        // the service says that its runner is down
        live.linked();
        let mut down = set(1, false, &[]);
        down.down = true;
        live.set(down);
        assert!(!live.has_jobs("a") && !live.has_jobs("b"), "no runner");
        let waited = crate::clock::timeout(within, live.reached(0)).await;
        assert!(waited.is_ok(), "a wait for a runner that is down");
        live.linked();
        assert!(live.has_jobs("b"), "a new process has said nothing yet");
    });
}
