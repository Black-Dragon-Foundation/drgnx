//! TLS through the platform verifier (Task 19). Each test runs in a child of this binary whose environment has
//! `SSL_CERT_FILE`, because rustls-platform-verifier finds the Linux store through rustls-native-certs, which loads
//! only from `SSL_CERT_FILE`/`SSL_CERT_DIR` when they are set, in the environment of its own process (and a process
//! never changes its own). The tests are Linux-only for that reason.
#![cfg(target_os = "linux")]

mod common;

use std::ffi::OsStr;
use std::path::PathBuf;
use std::sync::OnceLock;
use std::sync::atomic::Ordering;

use bifrost::upstream::{Upstream, UpstreamError, UpstreamOpts};
use bytes::Bytes;
use common::{Ca, localhost_leaf, make_ca, make_leaf, tls_server};
use http_body_util::{BodyExt, Full};
use hyper_util::client::proxy::matcher::Matcher;

struct Fixture {
    ca: Ca,
}

/// The environment variable that only the child of a test has ([`in_trusting_child`]).
const CHILD: &str = "BIFROST_TLS_TEST_CHILD";

/// A test runs its body in a child of this binary, whose environment names in `SSL_CERT_FILE` the file where the test's
/// CA goes ([`fixture`] writes it before the first client reads it). In the child this is true (the body goes on); in
/// the parent it starts the child, waits for it, fails with the child's output when it failed, and is false.
fn in_trusting_child(test: &str) -> bool {
    if stig::var_os(CHILD).is_some() {
        return true;
    }
    let dir = tempfile::tempdir().unwrap();
    let ca = dir.path().join("ca.pem");
    let run = raun::proc::rerun_test(
        test,
        false,
        &[("SSL_CERT_FILE", ca.as_os_str()), (CHILD, OsStr::new("1"))],
    )
    .expect("run the test in its child");
    assert!(
        run.status.success(),
        "{test} failed in its child:\n{}",
        run.output
    );
    false
}

/// The trusted CA, written to the file that `SSL_CERT_FILE` names (in the child's environment). Built once, on the
/// test's own thread before its runtime starts, so before the first client.
fn fixture() -> &'static Fixture {
    static FIXTURE: OnceLock<Fixture> = OnceLock::new();
    FIXTURE.get_or_init(|| {
        let ca = make_ca("bifrost test ca");
        let path = PathBuf::from(
            stig::var_os("SSL_CERT_FILE").expect("the test runs in its child (in_trusting_child)"),
        );
        saman::entry(|b| eitri::replace_file(b, &path, ca.pem.as_bytes()))
            .unwrap()
            .unwrap();
        Fixture { ca }
    })
}

/// A client; the test called [`fixture`] before its runtime started.
fn client() -> Upstream {
    // An empty matcher: the environment's proxy settings must not matter here.
    Upstream::with_proxy(UpstreamOpts::default(), Matcher::builder().build()).unwrap()
}

fn get(port: u16) -> http::Request<Full<Bytes>> {
    http::Request::get(format!("https://localhost:{port}/"))
        .body(Full::new(Bytes::new()))
        .unwrap()
}

#[test]
fn https_with_the_fixture_ca_through_ssl_cert_file() {
    if !in_trusting_child("https_with_the_fixture_ca_through_ssl_cert_file") {
        return;
    }
    let fx = fixture();
    saman::block_on_current(async {
        let srv = tls_server(localhost_leaf(&fx.ca)).await;
        let resp = client().send(get(srv.port)).await.unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(
            &resp.into_body().collect().await.unwrap().to_bytes()[..],
            b"ok"
        );
        assert_eq!(srv.requests.load(Ordering::SeqCst), 1);
    });
}

#[test]
fn an_unknown_ca_is_refused() {
    if !in_trusting_child("an_unknown_ca_is_refused") {
        return;
    }
    fixture();
    saman::block_on_current(async {
        let other = make_ca("some other ca");
        let srv = tls_server(localhost_leaf(&other)).await;
        let err = client().send(get(srv.port)).await.unwrap_err();
        assert!(matches!(err, UpstreamError::Tls(_)), "{err}");
        assert_eq!(
            srv.requests.load(Ordering::SeqCst),
            0,
            "no request bytes may reach an unverified server"
        );
    });
}

#[test]
fn a_wrong_hostname_is_refused() {
    if !in_trusting_child("a_wrong_hostname_is_refused") {
        return;
    }
    let fx = fixture();
    saman::block_on_current(async {
        let leaf = make_leaf(&fx.ca, &["wrong.test"], false, (2020, 1, 1), (2046, 1, 1));
        let srv = tls_server(leaf).await;
        let err = client().send(get(srv.port)).await.unwrap_err();
        assert!(matches!(err, UpstreamError::Tls(_)), "{err}");
        assert_eq!(srv.requests.load(Ordering::SeqCst), 0);
    });
}

#[test]
fn an_expired_leaf_is_refused() {
    if !in_trusting_child("an_expired_leaf_is_refused") {
        return;
    }
    let fx = fixture();
    saman::block_on_current(async {
        let leaf = make_leaf(&fx.ca, &["localhost"], true, (2019, 1, 1), (2020, 1, 1));
        let srv = tls_server(leaf).await;
        let err = client().send(get(srv.port)).await.unwrap_err();
        assert!(matches!(err, UpstreamError::Tls(_)), "{err}");
        assert_eq!(srv.requests.load(Ordering::SeqCst), 0);
    });
}
