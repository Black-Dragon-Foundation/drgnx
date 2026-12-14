//! test-pattern: example rows; the upstream sockets the proxy opens.

use super::*;

/// [C] The upstream connection the proxy opens sends a small write at once: with Nagle's delay, each small write of
/// a multiplexed stream (an HTTP/2 or TLS record) waits for the peer's delayed ACK, and a download moves in 40 ms steps.
#[test]
fn an_upstream_connection_has_no_nagle_delay() {
    saman::block_on_current(async {
        let up = echo().await;
        let s = tcp_connect(up).await.expect("the upstream accepts");
        assert!(s.nodelay().expect("the option"), "TCP_NODELAY is off");
    });
}
