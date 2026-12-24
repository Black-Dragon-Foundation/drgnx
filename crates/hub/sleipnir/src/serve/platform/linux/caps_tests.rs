//! The pins a start carries reach the job's caps (Linux's `job_caps`).

use crate::proto::Nonce;
use crate::serve::platform::job_caps;
use crate::serve::*;

/// Pattern D.  The pins the hub sends with a start reach the job's caps, which its proxy pins by; a start from an
/// older hub, which has no `pins`, still reads, with none.
#[test]
fn a_starts_pins_reach_the_jobs_caps() {
    let pins: Pins = vec![("registry.corp".into(), "10.0.0.5".parse().unwrap())];
    assert_eq!(job_caps(256, "img".into(), pins.clone()).pins, pins);
    let start = Frame::Start {
        r: JobRef {
            job: "a3f".into(),
            attempt: 1,
            nonce: Nonce([1; 16]),
        },
        image: None,
        env: vec![],
        net_hosts: vec![],
        net: vec![],
        pins,
        parser: String::new(),
    };
    let mut v = serde_json::to_value(&start).unwrap();
    v.as_object_mut().unwrap().remove("pins");
    let old: Frame = serde_json::from_value(v).unwrap();
    assert!(matches!(old, Frame::Start { pins, .. } if pins.is_empty()));
}
