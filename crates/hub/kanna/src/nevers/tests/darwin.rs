//! Podman machine's ports on the Mac that runs the test.

use super::*;

#[test]
#[ignore = "a Mac with podman machine"]
fn the_machines_ports_are_held() {
    let w = NeverSetWatch::default();
    saman::block_on_current(w.read_machine());
    let held = w.shared().read().unwrap().loopback_ports.clone();
    assert!(held.len() >= 2, "{held:?}");
}
