//! The network facts a runner's probe and its `net-changed` frame tell, as `runner net` reads them (runner networking
//! design §4.3, §8).
//!
//! test-pattern: [D] pure: a queue fed by hand (`test_queue`), frames as a runner would send them.

use super::*;
use sleipnir::proto::Facts;
use sleipnir::proto::net::{NetAddr, NetFact, NetKind};

/// An up Ethernet interface `eth0` with the address IP/24.
fn eth(ip: &str, mtu: u32) -> NetFact {
    NetFact {
        iface: "eth0".into(),
        kind: NetKind::Ethernet,
        addrs: vec![NetAddr {
            ip: ip.parse().unwrap(),
            prefix: 24,
        }],
        mtu,
        up: true,
        hint: None,
    }
}

fn probe(facts: Option<Facts>) -> Frame {
    Frame::ProbeResult {
        facts,
        missing: vec![],
        limits: None,
        features: vec![],
        mem_available_mib: 8192,
    }
}

// [D] pure: before the probe answers a runner has no interfaces and is not probed; its probe sets them, a `net-changed`
// frame replaces them, a probe that has no facts leaves the last ones, and an unknown runner is an error
#[test]
fn a_probe_and_a_net_changed_frame_set_the_interfaces_runner_net_shows() {
    saman::entry(|b| {
        saman::block_on_current(async move {
            let dir = tempfile::tempdir().unwrap();
            let (q, _rx) = test_queue(b, dir.path(), None, true);
            add(&q, "r1", 600);
            hello(&q, "r1", true, 100);
            let before = q.net_view(Some("r1")).await.unwrap();
            assert!(
                !before[0].probed && before[0].interfaces.is_empty(),
                "{before:?}"
            );

            let facts = Facts {
                net: vec![eth("192.168.1.20", 1500)],
                ..Facts::default()
            };
            frame(&q, "r1", probe(Some(facts)), 101);
            let got = q.net_view(Some("r1")).await.unwrap();
            assert!(got[0].probed, "{got:?}");
            assert_eq!(got[0].interfaces[0].iface, "eth0");
            assert_eq!(got[0].interfaces[0].addrs[0].addr, "192.168.1.20/24");
            assert_eq!(got[0].interfaces[0].addrs[0].class, "lan");

            // the host moved: the runner says so, with no probe asked
            let moved = Frame::NetChanged {
                net: vec![eth("100.64.2.7", 1500)],
            };
            frame(&q, "r1", moved, 200);
            let got = q.net_view(Some("r1")).await.unwrap();
            assert_eq!(got[0].interfaces[0].addrs[0].addr, "100.64.2.7/24");
            assert_eq!(got[0].interfaces[0].addrs[0].class, "cgnat");

            // a probe whose contract failed has no facts: it says nothing of the network
            frame(&q, "r1", probe(None), 201);
            let got = q.net_view(Some("r1")).await.unwrap();
            assert_eq!(got[0].interfaces[0].addrs[0].addr, "100.64.2.7/24");

            assert!(q.net_view(Some("nope")).await.is_err());
            let all = q.net_view(None).await.unwrap();
            assert!(all.iter().any(|r| r.name == "r1"), "{all:?}");
        })
    })
    .unwrap();
}
