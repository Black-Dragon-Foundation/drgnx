//! The host's network watch (runner networking design §8): `serve` starts it at its first hello and stops it at its end.
//! test-pattern: [D] `serve` driven by hand, with the loop's events (a thread's frames come back as events).

use super::*;

/// [D] this host: the first hello starts the watch of the kernel's network announcements (a netlink route socket; a
/// platform without one has none), and the end of `serve` stops its thread.
#[test]
fn the_first_hello_starts_the_network_watch_and_the_stop_ends_it() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let (mut s, _out, _calls, _up) = serve(b, d.path());
        let (events, _rx) = mpsc::channel();
        s.events = Some(events);
        assert!(s.net_watch.is_none(), "no watch before a hello");
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        assert_eq!(
            s.net_watch.is_some(),
            crate::platform::WATCHES_NET,
            "the hello starts the watch where the host announces its network"
        );
        s.net_stop(b);
        assert!(s.net_watch.is_none(), "the stop takes the watch");
    })
    .unwrap();
}
