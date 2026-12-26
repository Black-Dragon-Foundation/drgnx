//! The end of a probe's sessions (the fleet, 2026-12-23: `runner add` on a host with `MaxSessions 3` failed with "no more
//! sessions", for the `serve` of its probe still held one when the next step opened three): the probe returns only once
//! its `serve` has ended, and a `serve` that does not end ends the add with nothing kept. test-pattern: [D] the rig's
//! registry over its fake transport, whose `serve` ends when the test lets it go, and a clock that the test moves.

use super::*;
use crate::runners::registry::budgeted::ServeEnd;

/// The end of the input that ASKED tells of has come.
#[cfg(feature = "test-hooks")]
pub(super) async fn input_ended(asked: tokio::sync::oneshot::Receiver<()>) {
    // real time, only for a failure
    let told = stund::real::timeout(std::time::Duration::from_secs(20), asked).await;
    assert!(
        matches!(told, Ok(Ok(()))),
        "the serve never got the end of its input"
    );
}

/// What STEP gives, which waits for a `serve` that does not end: it still waits a moment before the bound, and it ends at
/// the bound, with no further move of the clock. The bound counts from before the input ended (the wait reads the clock,
/// then ends the input), so a test that saw that end moves the clock by the bound and no more.
#[cfg(feature = "test-hooks")]
pub(super) async fn at_its_bound<T>(step: crate::clock::Spawned<T>) -> T {
    use crate::runners::link::SERVE_END;
    let moment = std::time::Duration::from_millis(1);
    crate::clock::advance(SERVE_END - moment).await;
    assert!(!step.is_finished(), "the step ended before its bound");
    crate::clock::advance(moment).await;
    // real time, only for a failure
    match stund::real::timeout(std::time::Duration::from_secs(20), step).await {
        Ok(given) => given.unwrap(),
        Err(stund::Elapsed) => panic!("the step did not end at its bound"),
    }
}

/// R's next `serve` ends only when the test lets it go: what says that its input ended, and what lets it go.
pub(super) fn slow_end(
    r: &Rig,
) -> (
    tokio::sync::oneshot::Receiver<()>,
    tokio::sync::oneshot::Sender<()>,
) {
    let (input_ended, asked) = tokio::sync::oneshot::channel();
    let (let_go, gate) = tokio::sync::oneshot::channel();
    *saman::lock(&r.serve_end) = Some(ServeEnd {
        input_ended,
        let_go: gate,
    });
    (asked, let_go)
}

// the next step of an add opens its sessions when the probe returns: a `serve` that has not ended still holds one
#[test]
fn a_probe_returns_only_once_its_serve_has_ended() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let (mut asked, let_go) = slow_end(&r);
            let mut probe = std::pin::pin!(r.reg.probe_serve(&r.rec));
            // the probe first at each turn: one that returns without the end is seen before the end's word
            let early = tokio::select! {
                biased;
                p = &mut probe => Some(p.is_ok()),
                _ = &mut asked => None,
            };
            assert_eq!(early, None, "the probe returned while its serve still ran");
            // asked to end, and not ended: the probe still waits
            let early = tokio::select! {
                biased;
                p = &mut probe => Some(p.is_ok()),
                () = tokio::task::yield_now() => None,
            };
            assert_eq!(early, None, "the probe returned while its serve still ran");
            let_go.send(()).unwrap();
            probe.await.unwrap();
        })
    })
    .unwrap();
}

// a `serve` that does not start says why, on its standard error or with a `bye`: the add ends with those words, for they
// are what the user must know (another `serve` of the user holds the folder)
#[test]
fn a_probe_ends_with_the_words_of_a_serve_that_did_not_start() {
    use crate::runners::registry::budgeted::Refused;
    const HELD: &str = "another serve of hub h holds the runner folder /r (pid 7)";
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            for refused in [Refused::Stderr(HELD), Refused::Bye(HELD)] {
                *saman::lock(&r.refused_serve) = Some(refused);
                let e = match r.reg.probe_serve(&r.rec).await {
                    Ok(_) => panic!("a serve that did not start passed its probe"),
                    Err(e) => e.to_string(),
                };
                assert!(e.starts_with("r1: ") && e.contains(HELD), "{e}");
            }
        })
    })
    .unwrap();
}

// a `serve` ends when it heard nothing for `lost-s`, and a host's checks may take longer: the probe keeps its link with
// the link's own ping (the fleet, 2026-12-23: `runner add` failed after 46 s with "serve ended before it answered")
#[cfg(feature = "test-hooks")]
#[test]
fn a_probe_that_takes_longer_than_a_silent_link_may_last_is_answered() {
    saman::entry(|b| {
        crate::clock::on_virtual(async {
            let r = rig(b).await;
            let link = forseti::sizing::Link::default();
            // the first ping is sent at once, so the last of these comes after the bound
            let pings = u32::try_from(link.lost_s / link.ping_s).unwrap() + 2;
            *saman::lock(&r.slow_probe) = Some(pings);
            let (reg, rec) = (r.reg.clone(), r.rec.clone());
            let probe = crate::clock::spawn("test:probe", async move {
                reg.probe_serve(&rec).await.map_err(|e| e.to_string())
            });
            crate::clock::advance(link.ping() * pings).await;
            // real time, only for a failure
            let told = stund::real::timeout(std::time::Duration::from_secs(20), probe).await;
            let got = told.expect("the probe did not end").unwrap();
            assert_eq!(got.err(), None, "the probe lost its serve");
        })
    })
    .unwrap();
}

// the input of a remote command is a pipe that only a drop closes: a probe that shuts it down and keeps it waits for an
// end that never comes, on every host over ssh (the fleet, 2026-12-23)
#[test]
fn a_probe_ends_the_input_of_its_sessions_as_a_pipe_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let mut probe = std::pin::pin!(r.reg.probe_serve(&r.rec));
            // every task of the probe and of its played `serve` runs on this runtime: turns bound it, no clock
            for _ in 0..10_000 {
                let ended = tokio::select! {
                    biased;
                    p = &mut probe => Some(p.is_ok()),
                    () = tokio::task::yield_now() => None,
                };
                if let Some(ok) = ended {
                    assert!(ok, "the probe failed");
                    return;
                }
            }
            panic!("the probe's commands never got the end of their input");
        })
    })
    .unwrap();
}

// a command that reads its input to the end gets that end: the hub drops its side of the pipe and only then waits for the
// output (the played shell reads its whole input first)
#[test]
fn a_command_that_reads_its_whole_input_ends() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let r = rig(b).await;
            let cfg = r.reg.record_cfg(&r.rec);
            let mut run = std::pin::pin!(r.reg.sh(&cfg, "cat", b"words", PROBE));
            // every task of the command runs on this runtime: turns bound it, no clock
            for _ in 0..10_000 {
                let ended = tokio::select! {
                    biased;
                    out = &mut run => Some(out.map(|o| o.code)),
                    () = tokio::task::yield_now() => None,
                };
                if let Some(code) = ended {
                    assert!(matches!(code, Ok(0)), "the command failed");
                    let read = saman::lock(&r.inputs).last().map(|(_, n)| *n);
                    assert_eq!(read, Some(5), "the command read another input");
                    return;
                }
            }
            panic!("the command never got the end of its input");
        })
    })
    .unwrap();
}

// a `serve` that does not end: the add ends at the bound and says what did not end; no record is kept, and the next add
// of the same name works (virtual clock)
#[cfg(feature = "test-hooks")]
#[test]
fn an_add_whose_probe_does_not_end_keeps_nothing_and_the_next_one_works() {
    saman::entry(|b| {
        crate::clock::on_virtual(async {
            let r = rig_with(b, Some(b"sleipnir"), None).await;
            let params = || -> AddParams {
                serde_json::from_value(serde_json::json!({
                    "host": "h2", "name": "r2", "trust": "mine"
                }))
                .unwrap()
            };
            let names = || async {
                let all = r.store.list().await.unwrap();
                all.into_iter().map(|x| x.name).collect::<Vec<_>>()
            };
            let (asked, _never) = slow_end(&r);
            let (reg, first) = (r.reg.clone(), params());
            let add = crate::clock::spawn("test:add", async move { reg.add(first).await });
            input_ended(asked).await;
            assert!(!add.is_finished(), "the add ended before its probe");
            match at_its_bound(add).await {
                Ok(_) => panic!("the add went on while the serve of its probe still ran"),
                Err(e) => {
                    let e = e.to_string();
                    assert!(
                        e.starts_with("r2: ") && e.contains("did not end within 10 s"),
                        "{e}"
                    );
                }
            }
            assert_eq!(names().await, ["r1"], "nothing of r2 is kept");
            r.reg.add(params()).await.unwrap();
            assert_eq!(names().await, ["r1", "r2"]);
        })
    })
    .unwrap();
}
