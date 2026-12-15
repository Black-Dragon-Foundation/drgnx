//! A runner's network facts as the hub shows them (runner networking design §4.3, §6.3): each address with its class
//! (`gleipnir::net::policy::classify`, the one owner of the classes), and the notes the facts support. Facts only: nothing
//! here changes a network, and nothing here sends a packet.

use gleipnir::net::policy::{Class, HostAddrs, classify};
use runstav::methods::runners::{NetAddress, NetInterface, RunnerNet};
use sleipnir::proto::net::{NetFact, NetKind};

/// A tunnel's header on the wire: WireGuard adds 60 bytes over IPv4 and 80 over IPv6 (confirm at build time, design §6.3),
/// so a tunnel MTU above its uplink's minus this leaves no room for it.
const TUNNEL_HEADER: u32 = 80;

/// The least MTU that IPv6 needs on a link (RFC 8200): under it, IPv6 does not work there.
const IPV6_MIN_MTU: u32 = 1280;

/// The word the wire says for a class (the web policy's own, in snake case).
pub fn class_word(c: Class) -> &'static str {
    match c {
        Class::Public => "public",
        Class::Lan => "lan",
        Class::Ula => "ula",
        Class::LinkLocal => "link_local",
        Class::Cgnat => "cgnat",
        Class::Loopback => "loopback",
        Class::HostOwn => "host_own",
        Class::Never => "never",
    }
}

/// Whether an interface is a tunnel or an overlay's: a WireGuard link, a tun device, or a name an overlay tool uses.
fn overlay(f: &NetFact) -> bool {
    matches!(f.kind, NetKind::Wireguard | NetKind::Tun) || f.hint.is_some()
}

/// RUNNER's facts as the wire shows them: PROBED says whether its probe has answered (before it, FACTS is empty and
/// that means "not known", not "no interface").
pub fn runner_net(name: &str, probed: bool, facts: &[NetFact]) -> RunnerNet {
    RunnerNet {
        name: name.to_string(),
        probed,
        interfaces: facts.iter().map(interface).collect(),
        notes: if probed { notes(facts) } else { Vec::new() },
    }
}

fn interface(f: &NetFact) -> NetInterface {
    let none = HostAddrs::default();
    NetInterface {
        iface: f.iface.clone(),
        kind: f.kind.word().to_string(),
        up: f.up,
        mtu: f.mtu,
        addrs: f
            .addrs
            .iter()
            .map(|a| NetAddress {
                addr: format!("{}/{}", a.ip, a.prefix),
                class: class_word(classify(a.ip, &none)).to_string(),
            })
            .collect(),
        hint: f.hint.map(|h| h.word().to_string()),
    }
}

/// What the facts say that the user may act on, each as one line that names the interface:
/// - no interface that is up has an address (the host cannot be reached by network at all);
/// - a tunnel or overlay interface that is down;
/// - a tunnel whose MTU leaves no room for its header under the uplink's MTU (the link connects and then stalls on large
///   packets), or is under what IPv6 needs.
pub fn notes(facts: &[NetFact]) -> Vec<String> {
    let mut out = Vec::new();
    if !facts.iter().any(|f| f.up && !f.addrs.is_empty()) {
        out.push("no interface that is up has an address: the host has no network".to_string());
    }
    // the uplink: the least MTU of the interfaces that are up, have an address and are no tunnel
    let uplink = facts
        .iter()
        .filter(|f| {
            f.up && !f.addrs.is_empty() && !overlay(f) && f.kind != NetKind::Bridge && f.mtu > 0
        })
        .map(|f| f.mtu)
        .min();
    for f in facts.iter().filter(|f| overlay(f)) {
        if !f.up {
            out.push(format!("{}: the tunnel is down", f.iface));
            continue;
        }
        if f.mtu == 0 {
            continue;
        }
        if f.mtu < IPV6_MIN_MTU {
            out.push(format!(
                "{}: MTU {} is under {IPV6_MIN_MTU}, the least IPv6 needs: raise the tunnel's MTU",
                f.iface, f.mtu
            ));
        } else if let Some(up) = uplink
            && f.mtu + TUNNEL_HEADER > up
            && f.mtu > IPV6_MIN_MTU
        {
            out.push(format!(
                "{}: MTU {} leaves no room for the tunnel header under the uplink's {up}: it may stall on large packets; \
                 lower the tunnel's MTU to {} or clamp the MSS",
                f.iface,
                f.mtu,
                up.saturating_sub(TUNNEL_HEADER)
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use sleipnir::proto::net::{NetAddr, NetHint};

    fn fact(iface: &str, kind: NetKind, mtu: u32, up: bool, ip: Option<&str>) -> NetFact {
        NetFact {
            iface: iface.into(),
            kind,
            addrs: ip
                .map(|ip| NetAddr {
                    ip: ip.parse().unwrap(),
                    prefix: 24,
                })
                .into_iter()
                .collect(),
            mtu,
            up,
            hint: None,
        }
    }

    // [D] pure: each address is shown with its prefix and the class the web policy gives it; a tailnet's address is cgnat
    #[test]
    fn an_address_is_shown_with_its_prefix_and_its_class() {
        let mut ts = fact("tailscale0", NetKind::Tun, 1280, true, Some("100.64.1.9"));
        ts.hint = Some(NetHint::Tailscale);
        let eth = fact("eth0", NetKind::Ethernet, 1500, true, Some("192.168.1.20"));
        let r = runner_net("box", true, &[eth, ts]);
        assert_eq!(r.name, "box");
        assert_eq!(
            (
                r.interfaces[0].addrs[0].addr.as_str(),
                r.interfaces[0].addrs[0].class.as_str()
            ),
            ("192.168.1.20/24", "lan")
        );
        assert_eq!(r.interfaces[1].addrs[0].class, "cgnat");
        assert_eq!(r.interfaces[1].hint.as_deref(), Some("tailscale"));
        assert_eq!(r.interfaces[1].kind, "tun");
        assert!(r.notes.is_empty(), "{:?}", r.notes);
    }

    // [D] pure: before the probe answers the runner has no interfaces and no notes: not known, not "no network"
    #[test]
    fn a_runner_not_probed_yet_has_no_notes() {
        let r = runner_net("box", false, &[]);
        assert!(!r.probed);
        assert!(r.interfaces.is_empty() && r.notes.is_empty());
    }

    // [D] pure (design §6.3): a tunnel at the uplink's own MTU leaves no room for its header: the note names the interface,
    // the numbers and the MTU to set; a tunnel with room says nothing; one under IPv6's least says so
    #[test]
    fn a_tunnel_mtu_that_leaves_no_room_for_its_header_is_noted() {
        let eth = fact("eth0", NetKind::Ethernet, 1500, true, Some("192.168.1.20"));
        let wg = |mtu| fact("wg0", NetKind::Wireguard, mtu, true, Some("10.9.0.2"));
        assert!(notes(&[eth.clone(), wg(1420)]).is_empty());
        let n = notes(&[eth.clone(), wg(1500)]);
        assert_eq!(n.len(), 1, "{n:?}");
        assert!(
            n[0].starts_with("wg0: MTU 1500 leaves no room")
                && n[0].contains("uplink's 1500")
                && n[0].contains("to 1420"),
            "{n:?}"
        );
        let low = notes(&[eth, wg(1200)]);
        assert_eq!(low.len(), 1, "{low:?}");
        assert!(low[0].contains("under 1280"), "{low:?}");
    }

    // [D] pure: a tunnel that is down and a host with no interface up are noted; a bridge or a down plain interface is not
    #[test]
    fn a_tunnel_that_is_down_and_a_host_with_no_network_are_noted() {
        let eth = fact("eth0", NetKind::Ethernet, 1500, true, Some("192.168.1.20"));
        let wg = fact("wg0", NetKind::Wireguard, 1420, false, None);
        let docker = fact("docker0", NetKind::Bridge, 1500, false, Some("172.17.0.1"));
        let n = notes(&[eth, wg.clone(), docker.clone()]);
        assert_eq!(n, ["wg0: the tunnel is down".to_string()]);
        let none = notes(&[wg, docker]);
        assert!(
            none.iter().any(|l| l.contains("has no network")),
            "{none:?}"
        );
    }
}
