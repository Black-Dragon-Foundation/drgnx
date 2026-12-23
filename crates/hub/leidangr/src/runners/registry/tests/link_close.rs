//! The close of a runner's link before a step that needs its sessions (the fleet, December 2026: `check`, `bench` and
//! `remove` after a first link met "no more sessions"), and what an open says after a close that did not see the end.
//! test-pattern: [D] the rig's registry over its fake transport, whose `serve` ends when the test lets it go, and a clock
//! that the test moves.

#[cfg(feature = "test-hooks")]
use super::probe_end::input_ended;
use super::probe_end::slow_end;
use super::*;

/// The words of an open of r1's sessions, which are refused.
#[cfg(feature = "test-hooks")]
async fn refusal(r: &Rig) -> String {
    match r.reg.open_for(&r.reg.record_cfg(&r.rec), "true").await {
        Ok(_) => panic!("the sessions are free"),
        Err(e) => e.to_string(),
    }
}

// a link that closes for a step keeps the step waiting until its `serve` has ended there
#[test]
fn a_step_after_a_link_waits_for_the_end_of_its_serve() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            r.reg.connect(&r.rec).await.unwrap();
            let (mut asked, let_go) = slow_end(&r);
            let mut again = std::pin::pin!(r.reg.connect(&r.rec));
            let early = tokio::select! {
                biased;
                c = &mut again => Some(c.is_ok()),
                _ = &mut asked => None,
                // real time, only for a failure
                () = stund::real::sleep(std::time::Duration::from_secs(20)) => {
                    panic!("the serve never got the end of its input")
                }
            };
            assert_eq!(
                early, None,
                "the link came back while its old serve still ran"
            );
            let begun = serves(&r).len();
            for _ in 0..1000 {
                let early = tokio::select! {
                    biased;
                    c = &mut again => Some(c.is_ok()),
                    () = tokio::task::yield_now() => None,
                };
                assert_eq!(
                    early, None,
                    "the link came back while its old serve still ran"
                );
            }
            assert_eq!(serves(&r).len(), begun, "a second serve beside the old one");
            let_go.send(()).unwrap();
            again.await.unwrap();
            assert_eq!(serves(&r).len(), begun + 1);
        })
    })
    .unwrap();
}

// a `serve` that hangs: the step goes on at the bound, and while no open has worked since, a refused one names the close.
// An open that works ends that (virtual clock)
#[cfg(feature = "test-hooks")]
#[test]
fn a_refused_open_names_the_close_that_did_not_see_the_end() {
    saman::entry(|b| {
        crate::clock::on_virtual(async {
            let r = rig(b).await;
            r.reg.connect(&r.rec).await.unwrap();
            let session = r.q.session("r1").await.unwrap().expect("a link");
            let plain = refusal(&r).await;
            let (asked, _never) = slow_end(&r);
            let reg = r.reg.clone();
            let close =
                crate::clock::spawn(
                    "test:close",
                    async move { reg.close_link("r1", &session).await },
                );
            input_ended(asked).await;
            crate::clock::barrier().await;
            assert!(
                !close.is_finished(),
                "the close returned while the serve still ran"
            );
            crate::clock::advance(crate::runners::link::SERVE_END).await;
            close.await.unwrap();
            // the sessions are free here: the first open of a step takes them, and another one is refused
            let cfg = r.reg.record_cfg(&r.rec);
            saman::lock(&r.refuse).replace("no more sessions".into());
            let named = refusal(&r).await;
            assert!(
                named.contains("no more sessions")
                    && named.contains("its control session (`serve`)")
                    && named.contains("did not end within 10 s"),
                "{named}"
            );
            *saman::lock(&r.refuse) = None;
            let held = r.reg.open_for(&cfg, "true").await;
            assert!(held.is_ok(), "the sessions are free after the bound");
            assert_eq!(refusal(&r).await, plain, "an open that worked ends it");
        })
    })
    .unwrap();
}
