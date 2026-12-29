//! test-pattern: pure (D): a file store (`store`) and events by hand. A stop of a job here is a kill of its unit
//! ([`Effect::Kill`]), and the kill is never a wish: the stop has a due time, the clock asks for the kill again when the
//! job is still there at it, and a restart that finds the job alive asks for it too (audit finding 5).

use super::phase::{Phase, Site, Stop};
use super::testkit::*;
use super::transition::{Effect, Event, STOP_WAIT_S};

fn stop(at: u64) -> Event {
    Event::Stop(Stop {
        by: "you".into(),
        at,
    })
}

fn stopping_here(b: &saman::Blocking, dir: &std::path::Path) -> super::store::Store {
    let mut s = store(b, dir);
    s.submit(job("xl", &[]), &ctx(100)).unwrap();
    s.apply("xl", placed(Site::Local, 1, 101), &ctx(101))
        .unwrap();
    let fx = s.apply("xl", stop(102), &ctx(102)).unwrap();
    assert!(fx.contains(&("xl".into(), Effect::Kill)), "{fx:?}");
    s
}

// [D] pure (a file): a job stopping here is due when its stop's wait ends (it is the store's one time for it, kept in the
// row), and at that time the clock asks for the kill again: the job stays `Stopping`, its wait begins again
#[test]
fn a_job_stopping_here_is_due_and_the_clock_asks_for_its_kill_again() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let mut s = stopping_here(b, dir.path());
        assert_eq!(s.next_due(), Some(102 + STOP_WAIT_S));
        assert_eq!(
            reload(b, dir.path()).next_due(),
            Some(102 + STOP_WAIT_S),
            "the due time is read back after a restart"
        );
        assert!(s.run_due(&ctx(101 + STOP_WAIT_S)).unwrap().is_empty());
        let at = 102 + STOP_WAIT_S;
        let fx = s.run_due(&ctx(at)).unwrap();
        assert_eq!(
            fx,
            vec![("xl".into(), Effect::Kill)],
            "the kill is asked again"
        );
        assert!(
            matches!(
                s.get("xl").unwrap().phase,
                Phase::Stopping {
                    site: Site::Local,
                    since,
                    ..
                } if since == at
            ),
            "{:?}",
            s.get("xl").unwrap().phase
        );
        assert_eq!(s.next_due(), Some(at + STOP_WAIT_S), "and waits again");
    })
    .unwrap();
}

// [D] pure (a file): a hub restart that finds the unit of a stopping job alive keeps the job stopping and asks for its
// kill again (the stop was the user's, and the kill of the hub that is gone may not have run)
#[test]
fn a_restart_that_finds_a_stopping_job_alive_asks_for_its_kill() {
    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        drop(stopping_here(b, dir.path()));
        let mut back = reload(b, dir.path());
        let fx = back.restart(&|_| ALIVE, &ctx(200)).unwrap();
        assert!(fx.contains(&("xl".into(), Effect::Kill)), "{fx:?}");
        assert!(
            matches!(
                back.get("xl").unwrap().phase,
                Phase::Stopping {
                    site: Site::Local,
                    ..
                }
            ),
            "{:?}",
            back.get("xl").unwrap().phase
        );
        assert!(back.next_due().is_some(), "it has a due time");
    })
    .unwrap();
}
