//! The shell tracer's offers over its own socket, which is served on Linux only.

use super::super::shell::{OFFERS_MOST, accept_offers};
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::Arc;
use tokio::sync::Semaphore;

/// Fault: connections that say nothing hold threads of the hub's blocking pool with no limit, a place is not freed, or
/// one session's full places close another's offer.
#[test]
fn offers_over_the_limit_are_closed_at_once_and_a_freed_place_is_used_again() {
    fn skips(_b: &saman::Blocking, stream: UnixStream) {
        if let Ok(offer) = gleipnir::trace::accept(stream) {
            annall::done(offer.skip(), "skip");
        }
    }

    saman::entry(|b| {
        let dir = tempfile::tempdir().unwrap();
        let rt = saman::Executor::new(2).unwrap();
        let session = |name: &str| {
            let path = dir.path().join(name);
            let listener = rt
                .block_on(stofn::socket::bind_socket_async(&path))
                .unwrap();
            let places = Arc::new(Semaphore::new(OFFERS_MOST));
            let serving = rt.spawn(
                "test:offers",
                accept_offers(listener, name.to_owned(), places.clone(), || skips),
            );
            (path, places, serving)
        };
        let (one, places, _one) = session("one");
        let (other, _, _other) = session("other");
        let connect = |path: &std::path::Path| {
            let s = eitri::socket::connect_unix(b, path).unwrap();
            // below the supervisor's own wait, which would end a connection that was taken
            let within = gleipnir::trace::HANDOFF_WAIT / 3;
            s.set_read_timeout(Some(within)).unwrap();
            s
        };
        let heard = |mut s: UnixStream| {
            let mut out = Vec::new();
            s.read_to_end(&mut out).unwrap();
            String::from_utf8(out).unwrap()
        };
        let offers = |path: &std::path::Path| {
            let mut s = connect(path);
            s.write_all(b"{\"v\":1,\"scope\":\"step\",\"command\":\"x\"}\n")
                .unwrap();
            heard(s)
        };
        let mut silent: Vec<UnixStream> = (0..OFFERS_MOST).map(|_| connect(&one)).collect();
        // accepted in the order they came, so every place is taken before this one
        assert_eq!(heard(connect(&one)), "");
        assert_eq!(offers(&other), "skip\n");
        drop(silent.pop());
        drop(rt.block_on(places.acquire()).unwrap());
        assert_eq!(offers(&one), "skip\n");
        drop(silent);
    })
    .unwrap();
}
