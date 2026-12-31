//! test-pattern: example rows of the one more try for a lookup or a connect that failed, and of the reason of a 502.

use super::*;

const NAME: &str = "a.test:443";

fn listed() -> ProxyConfig {
    ProxyConfig {
        allow: vec![t(NAME)],
        ..ProxyConfig::default()
    }
}

fn public() -> SocketAddr {
    SocketAddr::new(IpAddr::V4(PUBLIC), 443)
}

fn failed(why: FailWhy) -> ProxyEvent {
    ProxyEvent::Failed {
        tag: 1,
        host: "a.test".into(),
        why,
    }
}

/// A rig whose connector refuses its first `refused` connects and then reaches an echo.
async fn refusing(refused: usize) -> Rig {
    let up = echo().await;
    let left = AtomicUsize::new(refused);
    rig_with(listed(), &[("a.test", vec![vec![public()]])], move |_| {
        if left
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
            .is_ok()
        {
            Box::pin(async { Err(io::Error::from(io::ErrorKind::ConnectionRefused)) })
        } else {
            tcp_connect(up)
        }
    })
}

#[test]
fn a_lookup_that_fails_once_is_asked_again() {
    saman::block_on_current(async {
        for (answers, fails) in [(vec![vec![public()]], 1), (vec![vec![], vec![public()]], 0)] {
            let up = echo().await;
            let mut r = rig(listed(), &[("a.test", answers)], &[(public(), up)]);
            r.resolver.fails.store(fails, Ordering::SeqCst);
            let p = r.listen(1);
            let (mut s, code) = connect_to(&p, NAME).await;
            assert_eq!(code, 200);
            assert!(echoes(&mut s, b"hello").await);
            assert_eq!(r.resolver.calls.load(Ordering::SeqCst), 2);
            assert_eq!(r.said(), Vec::new());
        }
    });
}

#[test]
fn a_lookup_that_fails_two_times_is_a_502_with_its_reason() {
    saman::block_on_current(async {
        for (fails, why) in [(2, FailWhy::LookupFailed), (0, FailWhy::LookupEmpty)] {
            let mut r = rig(listed(), &[("a.test", vec![vec![]])], &[]);
            r.resolver.fails.store(fails, Ordering::SeqCst);
            let p = r.listen(1);
            let (mut s, code) = connect_to(&p, NAME).await;
            assert_eq!(code, 502);
            assert!(closed(&mut s).await);
            assert_eq!(r.resolver.calls.load(Ordering::SeqCst), 2);
            assert_eq!(r.said(), vec![failed(why)]);
            assert_eq!(r.attempts(), Vec::new());
        }
    });
}

#[test]
fn the_second_answer_passes_the_same_checks() {
    saman::block_on_current(async {
        let private = SocketAddr::new(IpAddr::V4(LOOP), 443);
        let mut r = rig(listed(), &[("a.test", vec![vec![], vec![private]])], &[]);
        let p = r.listen(1);
        let (_s, code) = connect_to(&p, NAME).await;
        assert_eq!(code, 403);
        assert_eq!(
            r.said(),
            vec![ProxyEvent::Refused {
                tag: 1,
                target: NAME.into(),
                why: RefuseWhy::Private
            }]
        );
        assert_eq!(r.attempts(), Vec::new());
        // a refusal is not asked again
        assert_eq!(r.resolver.calls.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn a_connect_that_fails_once_is_made_again() {
    saman::block_on_current(async {
        let mut r = refusing(1).await;
        let p = r.listen(1);
        let (mut s, code) = connect_to(&p, NAME).await;
        assert_eq!(code, 200);
        assert!(echoes(&mut s, b"hello").await);
        assert_eq!(r.attempts(), vec![public(), public()]);
        assert_eq!(r.said(), Vec::new());
    });
}

#[test]
fn a_connect_that_fails_two_times_is_a_502_with_its_reason() {
    saman::block_on_current(async {
        let mut r = refusing(2).await;
        let p = r.listen(1);
        let (mut s, code) = connect_to(&p, NAME).await;
        assert_eq!(code, 502);
        assert!(closed(&mut s).await);
        assert_eq!(r.attempts(), vec![public(), public()]);
        assert_eq!(r.said(), vec![failed(FailWhy::ConnectFailed)]);
    });
}

#[test]
fn a_connect_that_times_out_has_no_time_for_a_second_try() {
    saman::block_on_current(async {
        let (connect, _attempts) = blackhole(public());
        let cfg = ProxyConfig {
            connect_timeout: Duration::from_millis(300),
            ..listed()
        };
        let mut r = rig_with(cfg, &[("a.test", vec![vec![public()]])], move |a| {
            connect(a)
        });
        let p = r.listen(1);
        let (_s, code) = connect_to(&p, NAME).await;
        assert_eq!(code, 502);
        assert_eq!(r.attempts(), vec![public()]);
        assert_eq!(r.said(), vec![failed(FailWhy::ConnectTimedOut)]);
    });
}

#[test]
fn the_web_policy_judges_the_second_answer_too() {
    saman::block_on_current(async {
        let w = web_on();
        let lan = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(192, 168, 1, 20)), 443);
        let mut r = rig(web_cfg(&w), &[("a.test", vec![vec![], vec![lan]])], &[]);
        let p = r.listen(1);
        let (_s, code) = connect_to(&p, NAME).await;
        assert_eq!(code, 403);
        assert_eq!(r.attempts(), Vec::new());
        assert_eq!(r.resolver.calls.load(Ordering::SeqCst), 2);
    });
}

#[test]
fn the_web_policy_asks_again_and_gives_the_reason() {
    saman::block_on_current(async {
        let w = web_on();
        let mut r = rig(web_cfg(&w), &[("a.test", vec![vec![]])], &[]);
        let p = r.listen(1);
        let (_s, code) = connect_to(&p, NAME).await;
        assert_eq!(code, 502);
        assert_eq!(r.resolver.calls.load(Ordering::SeqCst), 2);
        assert_eq!(r.said(), vec![failed(FailWhy::LookupEmpty)]);
    });
}
