//! test-pattern: pure (D): `serve` against the fake platform; the memory the fake reads and the platform's pressure level
//! are values the test gives. Other programs' load on a workstation: our jobs give way.

use super::*;

/// [D] (the user's ruling, 2026-12-14: on a desktop the user uses, our jobs give way) At critical a workstation's attempt
/// that uses less than it reserved is frozen for the load, marked so, and never killed.
#[test]
fn a_workstation_freezes_an_attempt_within_its_reserve_at_critical() {
    saman::entry(|b| {
        let d = tempfile::tempdir().unwrap();
        let pressure = Arc::new(Mutex::new(Some(Level::Normal)));
        let (mut s, out, calls, _) =
            serve_with(b, d.path(), Profile::Workstation, pressure.clone());
        s.handle(
            b,
            Frame::Hello {
                version: PROTO_VERSION,
                hub_id: "hubA".into(),
            },
        );
        s.ready(b);
        out.take();
        offer(b, &mut s);
        assert!(matches!(out.take().first(), Some(Frame::Admit { .. })));
        s.handle(
            b,
            Frame::Start {
                r: jr(),
                image: Some("img".into()),
                env: vec![],
                net_hosts: vec![],
                net: vec![],
                pins: vec![],
                parser: String::new(),
            },
        );
        *saman::lock(&pressure) = Some(Level::Danger);
        s.ready(b);
        assert_eq!(saman::lock(&calls).paused, vec!["j1".to_string()]);
        assert!(saman::lock(&calls).killed.is_empty());
        let dir = attempts::dir(&d.path().join("root"), "j1", 1);
        assert!(eitri::fs::exists(b, dir.join(crate::linux::jobexec::FROZEN_FOR_LOAD)).unwrap());
    })
    .unwrap();
}
