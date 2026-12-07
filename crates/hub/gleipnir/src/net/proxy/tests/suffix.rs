//! test-pattern: example rows over the proxy rig of `proxy::tests`; suffix allow entries.

use super::*;

/// [D] A suffix entry reaches a name under it and refuses its look-alikes, which are never connected.
#[test]
fn the_proxy_reaches_a_suffix_listed_name_and_refuses_its_look_alike() {
    saman::block_on_current(async {
        let up = echo().await;
        let port = up.port();
        let public = SocketAddr::new(IpAddr::V4(PUBLIC), port);
        let cfg = ProxyConfig {
            allow_suffix: vec![("cdn.test".into(), port)],
            ..ProxyConfig::default()
        };
        let mut r = rig(
            cfg,
            &[
                ("a.b.cdn.test", vec![vec![public]]),
                ("evilcdn.test", vec![vec![public]]),
                ("cdn.test", vec![vec![public]]),
            ],
            &[(public, up)],
        );
        let p = r.listen(1);

        let (mut s, code) = connect_to(&p, &format!("A.B.cdn.test.:{port}")).await;
        assert_eq!(code, 200);
        assert!(echoes(&mut s, b"hello").await);

        for other in [
            format!("evilcdn.test:{port}"),
            format!("cdn.test:{port}"),
            format!("cdn.test.evil.test:{port}"),
            format!("a.cdn.test:{}", port.wrapping_add(1).max(1)),
        ] {
            let (mut s, code) = connect_to(&p, &other).await;
            assert_eq!(code, 403, "{other}");
            assert!(closed(&mut s).await);
        }
        assert_eq!(
            r.attempts(),
            vec![public],
            "only the suffix-listed name was connected"
        );
        assert_eq!(r.said().len(), 4, "each look-alike was denied once");
    });
}

/// [D] An allow-list proxy that is asked to says each host it connected to once, and never one it refused; without the
/// ask it says nothing of a connect.
#[test]
fn an_allowlist_proxy_reports_the_hosts_it_reached_when_asked() {
    saman::block_on_current(async {
        for report_reached in [false, true] {
            let up = echo().await;
            let port = up.port();
            let public = SocketAddr::new(IpAddr::V4(PUBLIC), port);
            let cfg = ProxyConfig {
                allow_suffix: vec![("cdn.test".into(), port)],
                report_reached,
                ..ProxyConfig::default()
            };
            let mut r = rig(cfg, &[("a.cdn.test", vec![vec![public]])], &[(public, up)]);
            let p = r.listen(1);
            for _ in 0..2 {
                let (mut s, code) = connect_to(&p, &format!("A.cdn.test.:{port}")).await;
                assert_eq!(code, 200);
                assert!(echoes(&mut s, b"hello").await);
            }
            let (mut s, code) = connect_to(&p, &format!("other.test:{port}")).await;
            assert_eq!(code, 403);
            assert!(closed(&mut s).await);
            let said = r.said();
            let reached = ProxyEvent::Reached {
                tag: 1,
                host: "a.cdn.test".into(),
            };
            assert_eq!(said.contains(&reached), report_reached, "{said:?}");
            assert_eq!(said.len(), if report_reached { 2 } else { 1 }, "{said:?}");
        }
    });
}

/// [D] A pinned name needs an exact entry: a suffix never reaches it.
#[test]
fn a_suffix_does_not_reach_a_pinned_name() {
    saman::block_on_current(async {
        let up = echo().await;
        let port = up.port();
        let cfg = ProxyConfig {
            allow_suffix: vec![("x.test".into(), port)],
            pinned: vec![("db.x.test".into(), IpAddr::V4(LOOP))],
            ..ProxyConfig::default()
        };
        let public = SocketAddr::new(IpAddr::V4(PUBLIC), port);
        let mut r = rig(cfg, &[("web.x.test", vec![vec![public]])], &[(public, up)]);
        let p = r.listen(1);
        let target = format!("db.x.test:{port}");

        let (mut s, code) = connect_to(&p, &format!("web.x.test:{port}")).await;
        assert_eq!(code, 200, "an unpinned name under the suffix");
        assert!(echoes(&mut s, b"hello").await);
        assert_eq!(r.said(), vec![]);

        let (mut s, code) = connect_to(&p, &target).await;
        assert_eq!(code, 403, "the suffix alone");
        assert!(closed(&mut s).await);
        assert_eq!(
            r.said(),
            vec![ProxyEvent::Denied {
                tag: 1,
                target: t(&target)
            }]
        );

        r.handle.allow(t(&target));
        let (mut s, code) = connect_to(&p, &target).await;
        assert_eq!(code, 200, "with the exact entry");
        assert!(echoes(&mut s, b"hello").await);
    });
}
