//! The sockets standard (docs/develop/standards/sockets.md): a bind or a connect that blocks its thread takes the token,
//! and its `_async` form gives the same stream or listener from a runtime. The session socket is the owner's only.
//! test-pattern: D (a temp folder and a loopback port; each call checked against what the peer sees).

use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;

#[test]
fn a_unix_listener_and_stream_meet_through_the_token_forms() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("s.sock");
    saman::entry(|b| {
        let listener = stofn::socket::listen_unix(b, &path).unwrap();
        let again = stofn::socket::listen_unix(b, &path).unwrap_err();
        assert_eq!(again.kind(), std::io::ErrorKind::AddrInUse);
        let mut client = stofn::socket::connect_unix(b, &path).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        client.write_all(b"ping").unwrap();
        let mut got = [0u8; 4];
        peer.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"ping");
        let none = stofn::socket::connect_unix(b, d.path().join("none")).unwrap_err();
        assert_eq!(none.kind(), std::io::ErrorKind::NotFound);
    })
    .unwrap();
}

#[test]
fn a_tcp_stream_reaches_a_loopback_listener_with_and_without_a_bound() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    saman::entry(|b| {
        let mut plain = stofn::socket::connect_tcp(b, addr).unwrap();
        let mut bounded =
            stofn::socket::connect_tcp_timeout(b, &addr, std::time::Duration::from_secs(5))
                .unwrap();
        let (mut one, _) = listener.accept().unwrap();
        let (mut two, _) = listener.accept().unwrap();
        plain.write_all(b"a").unwrap();
        bounded.write_all(b"b").unwrap();
        let (mut x, mut y) = ([0u8; 1], [0u8; 1]);
        one.read_exact(&mut x).unwrap();
        two.read_exact(&mut y).unwrap();
        assert_eq!((&x, &y), (b"a", b"b"));
    })
    .unwrap();
}

#[test]
fn each_async_form_gives_what_its_call_gives() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("a.sock");
    let tcp = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = tcp.local_addr().unwrap();
    let exec = saman::Executor::new(1).unwrap();
    exec.block_on(async {
        // a connect completes in the kernel's queue: nothing accepts here
        let _listener = stofn::socket::listen_unix_async(&path).await.unwrap();
        let _client = stofn::socket::connect_unix_async(&path).await.unwrap();
        let _one = stofn::socket::connect_tcp_async(addr).await.unwrap();
        let _two =
            stofn::socket::connect_tcp_timeout_async(addr, std::time::Duration::from_secs(5))
                .await
                .unwrap();
        let none = stofn::socket::connect_unix_async(d.path().join("none"))
            .await
            .unwrap_err();
        assert_eq!(none.kind(), std::io::ErrorKind::NotFound);
    });
}

/// The session socket: a stale one is replaced, and the new one is the owner's only (mode 0600).
#[test]
fn a_session_socket_replaces_a_stale_one_and_is_the_owners_only() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("session.sock");
    saman::entry(|b| {
        drop(stofn::socket::listen_unix(b, &path).unwrap());
        let listener = stofn::socket::bind_socket(b, &path).unwrap();
        let mode = eitri::fs::metadata(b, &path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _client = stofn::socket::connect_unix(b, &path).unwrap();
        assert!(listener.accept().is_ok());
    })
    .unwrap();
}
