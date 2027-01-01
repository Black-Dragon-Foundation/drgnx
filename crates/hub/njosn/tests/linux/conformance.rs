//! test-pattern: real tasks (C). The seccomp-listener standard (docs/develop/standards/seccomp-listener.md): njosn is the
//! one crate that makes and serves a listener. The scanner's refusal of each name outside njosn is tested in
//! `xtask/tests/standards.rs` (`no_listener_outside_owner_refuses_each_pattern`); here is the owner's side, that its API
//! makes a listener a task can be answered by.
#![cfg(target_os = "linux")]

use std::sync::mpsc;

use njosn::{CallKind, CallSet, Event, InstallOptions, Listener, Options};

/// `install` and `Listener` are the whole path: a task under the filter is answered `continue` and its open is seen.
#[test]
fn the_owner_makes_and_serves_a_listener() {
    saman::entry(|b| {
        let (fd_tx, fd_rx) = mpsc::channel();
        // kept until the listener has started: a drop of the handle of a thread that installed a filter can wait for
        // that thread's end, which only this listener lets happen
        let work = saman::spawn_thread("njosn-conformance", move |_b| {
            let fd = njosn::install(&InstallOptions {
                calls: CallSet::Opens,
                wait_killable: false,
                restart_before_recv: false,
            })
            .expect("install");
            fd_tx.send(fd).expect("the fd");
            let p = std::ffi::CString::new("/njosn-conformance").unwrap();
            // SAFETY: a valid C string; the open fails with ENOENT, which is the kernel's answer after `continue`.
            let fd = unsafe { libc::open(p.as_ptr(), libc::O_RDONLY) };
            assert_eq!(fd, -1);
        })
        .unwrap();
        let fd = saman::recv(b, &fd_rx).unwrap();
        let (tx, rx) = mpsc::sync_channel(64);
        let listener = Listener::start(fd, Options::default(), tx).unwrap();
        let mut seen = Vec::new();
        while let Ok(e) = saman::recv(b, &rx) {
            seen.push(e);
        }
        let ended = listener.join();
        assert!(saman::join(b, work).is_ok());
        assert!(
            seen.iter()
                .any(|e| matches!(e, Event::Call(c) if c.kind == CallKind::Open
                && c.path.as_deref() == Some(std::path::Path::new("/njosn-conformance")))),
            "{seen:?}"
        );
        assert_eq!(ended.error, None);
    })
    .unwrap();
}
