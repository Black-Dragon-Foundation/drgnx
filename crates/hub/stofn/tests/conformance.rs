//! The session socket (docs/develop/standards/sockets.md): a stale one is replaced, and the new one is the owner's only.
//! test-pattern: D (a temp folder; the call checked against the file it leaves).

use std::os::unix::fs::PermissionsExt;

#[test]
fn a_session_socket_replaces_a_stale_one_and_is_the_owners_only() {
    let d = tempfile::tempdir().unwrap();
    let path = d.path().join("session.sock");
    saman::entry(|b| {
        drop(eitri::socket::listen_unix(b, &path).unwrap());
        let listener = stofn::socket::bind_socket(b, &path).unwrap();
        let mode = eitri::fs::metadata(b, &path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let _client = eitri::socket::connect_unix(b, &path).unwrap();
        assert!(listener.accept().is_ok());
    })
    .unwrap();
}
