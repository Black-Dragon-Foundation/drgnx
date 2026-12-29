//! test-pattern: example rows over the proxy rig of `proxy::tests`; the user's proxy behind ours. Both proxies here
//! are on loopback: the user's proxy may be, because the user named it.

use super::*;
use crate::net::proxy::{Upstream, UpstreamFailure};

/// A user's proxy on loopback that answers every CONNECT with ANSWER, then sends AFTER and echoes. With an empty
/// ANSWER it closes the connection. The heads it got are on the receiver.
async fn users_proxy(
    answer: &'static str,
    after: Vec<u8>,
) -> (SocketAddr, mpsc::UnboundedReceiver<String>) {
    let l = tokio::net::TcpListener::bind((LOOP, 0)).await.unwrap();
    let a = l.local_addr().unwrap();
    let (tx, rx) = mpsc::unbounded_channel();
    saman::spawn("users-proxy", async move {
        while let Ok((mut c, _)) = l.accept().await {
            let (tx, after) = (tx.clone(), after.clone());
            saman::spawn("users-proxy-conn", async move {
                let head = read_head(&mut c).await;
                saman::delivered(tx.send(head), "the head the user's proxy got");
                if answer.is_empty()
                    || c.write_all(answer.as_bytes()).await.is_err()
                    || c.write_all(&after).await.is_err()
                {
                    return;
                }
                let (mut r, mut w) = c.split();
                if let Err(e) = tokio::io::copy(&mut r, &mut w).await {
                    tracing::debug!(error = %e, "the user's proxy ended with a reset");
                }
            })
            .detach("a connection lives until its client closes");
        }
    })
    .detach("the user's proxy lives until the test's runtime ends");
    (a, rx)
}

const OK: &str = "HTTP/1.1 200 Connection established\r\n\r\n";

fn through_users(at: SocketAddr, no_proxy: &str, names: &[&str]) -> ProxyConfig {
    let up = Upstream::parse(&format!("http://user:pw%21@{at}"), no_proxy).unwrap();
    ProxyConfig {
        allow: names.iter().map(|n| t(n)).collect(),
        upstream: Some(up),
        ..ProxyConfig::default()
    }
}

#[test]
fn a_private_address_behind_the_users_proxy_is_refused() {
    saman::block_on_current(async {
        let (at, mut got) = users_proxy(OK, Vec::new()).await;
        let cfg = through_users(at, "", &["in.test:443", "localhost:443", "10.0.0.1:443"]);
        let private = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 443);
        let r = rig(cfg, &[("in.test", vec![vec![private]])], &[]);
        let p = r.listen(1);
        for target in ["in.test:443", "localhost:443", "10.0.0.1:443"] {
            let (_s, code) = connect_to(&p, target).await;
            assert_eq!(code, 403, "{target}");
        }
        assert!(got.try_recv().is_err(), "the user's proxy was asked");
    });
}

#[test]
fn a_name_that_does_not_resolve_here_is_the_users_proxys_to_judge() {
    saman::block_on_current(async {
        let (at, mut got) = users_proxy(OK, Vec::new()).await;
        let r = rig(through_users(at, "", &["out.test:443"]), &[], &[]);
        let p = r.listen(1);
        let (mut s, code) = connect_to(&p, "out.test:443").await;
        assert_eq!(code, 200);
        assert!(echoes(&mut s, b"hello").await);
        let head = got.recv().await.unwrap();
        assert!(
            head.starts_with("CONNECT out.test:443 HTTP/1.1\r\n"),
            "{head}"
        );
        // "user:pw!", the `%21` decoded
        assert!(
            head.contains("Proxy-Authorization: Basic dXNlcjpwdyE=\r\n"),
            "{head}"
        );
    });
}

#[test]
fn a_host_that_no_proxy_names_is_reached_direct() {
    saman::block_on_current(async {
        let (at, mut got) = users_proxy(OK, Vec::new()).await;
        let up = echo().await;
        let port = up.port();
        let public = SocketAddr::new(IpAddr::V4(PUBLIC), port);
        let name = format!("a.direct.test:{port}");
        let cfg = through_users(at, "other.test,.direct.test", &[&name]);
        let r = rig(
            cfg,
            &[("a.direct.test", vec![vec![public]])],
            &[(public, up)],
        );
        let p = r.listen(1);
        let (mut s, code) = connect_to(&p, &name).await;
        assert_eq!(code, 200);
        assert!(echoes(&mut s, b"hello").await);
        assert!(got.try_recv().is_err(), "the user's proxy was asked");
    });
}

#[test]
fn a_redirect_of_the_users_proxy_is_not_followed() {
    saman::block_on_current(async {
        let moved = "HTTP/1.1 302 Found\r\nLocation: http://elsewhere.test/\r\n\r\n";
        let (at, _got) = users_proxy(moved, Vec::new()).await;
        let r = rig(through_users(at, "", &["out.test:443"]), &[], &[]);
        let p = r.listen(1);
        let (_s, code) = connect_to(&p, "out.test:443").await;
        assert_eq!(code, 502);
    });
}

#[test]
fn the_size_limit_holds_through_the_users_proxy() {
    saman::block_on_current(async {
        let (at, _got) = users_proxy(OK, vec![b'x'; 4096]).await;
        let cfg = ProxyConfig {
            byte_limit: Some(10),
            ..through_users(at, "", &["out.test:443"])
        };
        let r = rig(cfg, &[], &[]);
        let p = r.listen(1);
        let (mut s, code) = connect_to(&p, "out.test:443").await;
        assert_eq!(code, 200);
        let mut got = Vec::new();
        let ended = timeout(WAIT, s.read_to_end(&mut got)).await;
        assert!(ended.is_ok(), "the tunnel did not end");
        assert!(got.len() < 4096, "{} bytes came through", got.len());
        assert!(r.handle.over_limit());
    });
}

#[test]
fn no_secret_of_the_users_proxy_is_printed() {
    let at = SocketAddr::new(IpAddr::V4(LOOP), 3128);
    let printed = format!("{:?}", through_users(at, "", &[]));
    assert!(
        !printed.contains("pw") && !printed.contains("dXNl"),
        "{printed}"
    );
    let why = Upstream::parse("socks5://user:pw@proxy.test:1", "").unwrap_err();
    assert!(!why.to_string().contains("pw"), "{why}");
}

#[test]
fn a_slash_before_the_at_sign_is_refused_without_a_word_of_the_secret() {
    let why = Upstream::parse("http://alice:8080/x@proxy.test:3128", "").unwrap_err();
    assert!(!why.to_string().contains("alice"), "{why}");
}

#[test]
fn no_proxy_reads_ports_ranges_and_spaces() {
    let up = Upstream::parse(
        "http://proxy.test:3128",
        "bad.test:x, [2001:db8::1]:443 93.184.0.0/16,.corp.test 1.2.3.4",
    )
    .unwrap();
    let direct = |target: &str| up.bypasses(&t(target));
    assert!(direct("[2001:db8::1]:443"));
    assert!(direct("93.184.215.14:8443"));
    assert!(direct("a.corp.test:443"));
    assert!(direct("1.2.3.4:443"));
    for proxied in [
        "bad.test:443",
        "[2001:db8::1]:444",
        "93.185.0.1:443",
        "11.2.3.4:443",
        "corp.test.other:443",
    ] {
        assert!(!direct(proxied), "{proxied}");
    }
}

/// The status of a CONNECT through a user's proxy that answers ANSWER, and why the proxy of ours says it failed.
async fn refused_by(answer: &'static str) -> (u16, Option<UpstreamFailure>) {
    let (at, _got) = users_proxy(answer, Vec::new()).await;
    let cfg = ProxyConfig {
        // no answer here is late: a slow machine must not turn one into `TimedOut`
        upstream_timeout: Duration::from_secs(30),
        max_head: 64,
        ..through_users(at, "", &["out.test:443"])
    };
    let r = rig(cfg, &[], &[]);
    let p = r.listen(1);
    let (_s, code) = connect_to(&p, "out.test:443").await;
    (code, r.handle.upstream_failure())
}

#[test]
fn why_the_users_proxy_failed_is_on_the_handle() {
    saman::block_on_current(async {
        for (answer, why) in [
            (
                "HTTP/1.1 407 Proxy Authentication Required\r\n\r\n",
                UpstreamFailure::NeedsCredentials,
            ),
            (
                "HTTP/1.1 403 Forbidden\r\n\r\n",
                UpstreamFailure::Refused(403),
            ),
            ("", UpstreamFailure::NoAnswer),
            (
                "HTTP/1.1 200 xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\r\n\r\n",
                UpstreamFailure::BadAnswer,
            ),
        ] {
            assert_eq!(refused_by(answer).await, (502, Some(why)), "{answer}");
        }
    });
}

#[test]
fn a_name_with_one_private_answer_and_a_metadata_name_are_refused() {
    saman::block_on_current(async {
        let (at, mut got) = users_proxy(OK, Vec::new()).await;
        let cfg = through_users(at, "", &["two.test:443", "metadata.google.internal:443"]);
        let public = SocketAddr::new(IpAddr::V4(PUBLIC), 443);
        let private = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 1)), 443);
        let r = rig(cfg, &[("two.test", vec![vec![public, private]])], &[]);
        let p = r.listen(1);
        for target in ["two.test:443", "metadata.google.internal:443"] {
            let (_s, code) = connect_to(&p, target).await;
            assert_eq!(code, 403, "{target}");
        }
        assert!(got.try_recv().is_err(), "the user's proxy was asked");
    });
}
