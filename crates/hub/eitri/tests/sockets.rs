//! The sockets standard (docs/develop/standards/sockets.md): a bind or a connect that blocks its thread takes the token,
//! and its `_async` form gives the same stream or listener from a runtime.
//! test-pattern: D (a temp folder and a loopback port; each call checked against what the peer sees).

use std::io::{Read, Write};

use eitri::socket;

#[test]
fn a_unix_listener_and_stream_meet_through_the_token_forms() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("s.sock");
    saman::entry(|b| {
        let listener = socket::listen_unix(b, &path).unwrap();
        let again = socket::listen_unix(b, &path).unwrap_err();
        assert_eq!(again.kind(), std::io::ErrorKind::AddrInUse);
        let mut client = socket::connect_unix(b, &path).unwrap();
        let (mut peer, _) = listener.accept().unwrap();
        client.write_all(b"ping").unwrap();
        let mut got = [0u8; 4];
        peer.read_exact(&mut got).unwrap();
        assert_eq!(&got, b"ping");
        let none = socket::connect_unix(b, d.path().join("none")).unwrap_err();
        assert_eq!(none.kind(), std::io::ErrorKind::NotFound);
    })
    .unwrap();
}

#[test]
fn a_tcp_stream_reaches_a_loopback_listener_with_and_without_a_bound() {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();
    saman::entry(|b| {
        let mut plain = socket::connect_tcp(b, addr).unwrap();
        let mut bounded =
            socket::connect_tcp_timeout(b, &addr, std::time::Duration::from_secs(5)).unwrap();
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

/// A refused port refuses a connect, and nothing else can take it while it is held: a bind of the same port fails (a
/// port that was bound and dropped could be given to another socket before the connect).
#[test]
fn a_refused_port_refuses_a_connect_and_stays_taken_while_held() {
    let held = socket::refused_port().unwrap();
    let port = held.port();
    saman::entry(|b| {
        let refused = socket::connect_tcp(b, ("127.0.0.1", port)).unwrap_err();
        assert_eq!(refused.kind(), std::io::ErrorKind::ConnectionRefused);
    })
    .unwrap();
    let taken = std::net::TcpListener::bind(("127.0.0.1", port)).unwrap_err();
    assert_eq!(taken.kind(), std::io::ErrorKind::AddrInUse);
    drop(held);
    assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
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
        let _listener = socket::listen_unix_async(&path).await.unwrap();
        let _client = socket::connect_unix_async(&path).await.unwrap();
        let _one = socket::connect_tcp_async(addr).await.unwrap();
        let _two = socket::connect_tcp_timeout_async(addr, std::time::Duration::from_secs(5))
            .await
            .unwrap();
        let none = socket::connect_unix_async(d.path().join("none"))
            .await
            .unwrap_err();
        assert_eq!(none.kind(), std::io::ErrorKind::NotFound);
    });
}
