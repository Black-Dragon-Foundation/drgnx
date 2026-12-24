//! The network facts of a runner (runner networking design §4.3): each interface's kind, addresses and MTU, which the
//! runner reads from the OS and tells the hub in `probe-result`. Facts only: nothing here changes a network. The
//! hub gives each address its class (`gleipnir::net::policy::classify`, the one owner of the classes).

use serde::{Deserialize, Serialize};
use std::net::IpAddr;

/// What an interface is, from its link type.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetKind {
    Ethernet,
    Wireguard,
    Tun,
    Bridge,
    Other,
}

impl NetKind {
    /// The word `runner net` shows.
    pub fn word(self) -> &'static str {
        match self {
            NetKind::Ethernet => "ethernet",
            NetKind::Wireguard => "wireguard",
            NetKind::Tun => "tun",
            NetKind::Bridge => "bridge",
            NetKind::Other => "other",
        }
    }
}

/// The overlay tool an interface's name suggests. A guess: a wrong one changes only the text of `runner net`, never what
/// the hub does.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum NetHint {
    Tailscale,
    Netbird,
    Nebula,
    Zerotier,
    Innernet,
}

impl NetHint {
    /// The tool's name as `runner net` shows it.
    pub fn word(self) -> &'static str {
        match self {
            NetHint::Tailscale => "tailscale",
            NetHint::Netbird => "netbird",
            NetHint::Nebula => "nebula",
            NetHint::Zerotier => "zerotier",
            NetHint::Innernet => "innernet",
        }
    }
}

/// One address of an interface, with its prefix length.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetAddr {
    pub ip: IpAddr,
    pub prefix: u8,
}

/// One interface of the runner's host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetFact {
    pub iface: String,
    pub kind: NetKind,
    #[serde(default)]
    pub addrs: Vec<NetAddr>,
    /// The interface's MTU in bytes (0: not read).
    #[serde(default)]
    pub mtu: u32,
    /// The interface is up (the kernel's `IFF_UP`).
    #[serde(default)]
    pub up: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<NetHint>,
}

/// The link type of an Ethernet interface (`ARPHRD_ETHER`).
const ARPHRD_ETHER: u32 = 1;

/// The kind of an interface from what the kernel says of it: its link type ARPHRD (`/sys/class/net/IF/type`), the
/// `DEVTYPE` of its `uevent`, whether it has a `bridge` folder and whether it has a `tun_flags` file.
pub fn kind_of(arphrd: u32, devtype: &str, bridge: bool, tun: bool) -> NetKind {
    if devtype == "wireguard" {
        NetKind::Wireguard
    } else if bridge || devtype == "bridge" {
        NetKind::Bridge
    } else if tun {
        NetKind::Tun
    } else if arphrd == ARPHRD_ETHER {
        NetKind::Ethernet
    } else {
        NetKind::Other
    }
}

/// The tool an interface's name suggests: `tailscale0`, `wt0` and `netbird…`, `nebula1`, `zt…` and `innernet…`.
pub fn hint_of(iface: &str) -> Option<NetHint> {
    let numbered = |prefix: &str| {
        iface
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|c| c.is_ascii_digit()))
    };
    if iface.starts_with("tailscale") {
        Some(NetHint::Tailscale)
    } else if numbered("wt") || iface.starts_with("netbird") {
        Some(NetHint::Netbird)
    } else if iface.starts_with("nebula") {
        Some(NetHint::Nebula)
    } else if iface.len() > 2 && iface.starts_with("zt") {
        Some(NetHint::Zerotier)
    } else if iface.starts_with("innernet") {
        Some(NetHint::Innernet)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // [D] pure: the kind comes from the link type, `uevent`'s DEVTYPE and the two marker entries, in that order
    #[test]
    fn a_kind_comes_from_the_link_type_and_what_the_kernel_marks() {
        assert_eq!(kind_of(1, "", false, false), NetKind::Ethernet);
        assert_eq!(kind_of(1, "wlan", false, false), NetKind::Ethernet);
        // wireguard has no hardware type (ARPHRD_NONE), its DEVTYPE says it
        assert_eq!(
            kind_of(65534, "wireguard", false, false),
            NetKind::Wireguard
        );
        assert_eq!(kind_of(1, "bridge", false, false), NetKind::Bridge);
        assert_eq!(kind_of(1, "", true, false), NetKind::Bridge);
        assert_eq!(kind_of(65534, "", false, true), NetKind::Tun);
        assert_eq!(kind_of(772, "", false, false), NetKind::Other);
    }

    // [D] pure: a name that the tools use gives a hint; any other name gives none
    #[test]
    fn a_name_the_overlay_tools_use_gives_a_hint() {
        assert_eq!(hint_of("tailscale0"), Some(NetHint::Tailscale));
        assert_eq!(hint_of("wt0"), Some(NetHint::Netbird));
        assert_eq!(hint_of("netbird"), Some(NetHint::Netbird));
        assert_eq!(hint_of("nebula1"), Some(NetHint::Nebula));
        assert_eq!(hint_of("ztabcdef12"), Some(NetHint::Zerotier));
        assert_eq!(hint_of("innernet-home"), Some(NetHint::Innernet));
        for plain in [
            "eth0", "enp3s0", "wlan0", "wg0", "wt", "wtx", "zt", "docker0", "lo",
        ] {
            assert_eq!(hint_of(plain), None, "{plain}");
        }
    }

    // [D] pure: a fact round-trips through the wire's JSON, and an old peer's fact with only a name and a kind reads
    #[test]
    fn a_fact_round_trips_and_a_bare_one_reads() {
        let fact = NetFact {
            iface: "tailscale0".into(),
            kind: NetKind::Tun,
            addrs: vec![NetAddr {
                ip: "100.64.1.9".parse().unwrap(),
                prefix: 32,
            }],
            mtu: 1280,
            up: true,
            hint: Some(NetHint::Tailscale),
        };
        let text = serde_json::to_string(&fact).unwrap();
        assert_eq!(serde_json::from_str::<NetFact>(&text).unwrap(), fact);
        let bare: NetFact = serde_json::from_str(r#"{"iface":"eth0","kind":"ethernet"}"#).unwrap();
        assert_eq!(
            (bare.mtu, bare.up, bare.addrs.len(), bare.hint),
            (0, false, 0, None)
        );
    }
}
