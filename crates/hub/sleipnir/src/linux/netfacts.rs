//! The host's interfaces as facts (runner networking design §4.3): each interface's kind, addresses, MTU and state, read
//! from the OS (`getifaddrs`, and the kernel's `/sys/class/net/IFACE` files). Facts only: it runs no program and changes
//! nothing. `probe::Probe::file_facts` calls [`read`]; the hub gets the list in `probe-result`.

use crate::proto::net::{NetAddr, NetFact, hint_of, kind_of};
use std::collections::BTreeMap;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::Path;

/// One row of the OS's address list: an interface, whether it is up and a loopback, and one address when the row has one
/// (an interface with no address has a row with none).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IfRow {
    pub name: String,
    pub up: bool,
    pub loopback: bool,
    pub addr: Option<NetAddr>,
}

/// The interfaces of this host with their facts: the OS's rows, and the kernel's files under SYS (`/sys`).
pub fn read(b: &saman::Blocking, sys: &Path) -> Vec<NetFact> {
    match os_rows() {
        Ok(rows) => facts(b, sys, &rows),
        Err(e) => {
            annall::eline!("sleipnir: the host's interfaces cannot be read: {e}");
            Vec::new()
        }
    }
}

/// The facts of the interfaces in ROWS (a loopback is none of them), sorted by name: the kernel's files for each under
/// SYS give its MTU, its link type and its kind.
pub fn facts(b: &saman::Blocking, sys: &Path, rows: &[IfRow]) -> Vec<NetFact> {
    let mut by_name: BTreeMap<&str, (bool, Vec<NetAddr>)> = BTreeMap::new();
    for r in rows.iter().filter(|r| !r.loopback) {
        let entry = by_name.entry(r.name.as_str()).or_default();
        entry.0 |= r.up;
        entry.1.extend(r.addr);
    }
    by_name
        .into_iter()
        .map(|(name, (up, addrs))| {
            let dir = sys.join("class/net").join(name);
            let number = |file: &str| {
                eitri::fs::read_sys_to_string(b, sys, dir.join(file))
                    .ok()
                    .and_then(|t| t.trim().parse::<u32>().ok())
                    .unwrap_or(0)
            };
            let uevent =
                eitri::fs::read_sys_to_string(b, sys, dir.join("uevent")).unwrap_or_default();
            NetFact {
                iface: name.to_string(),
                kind: kind_of(
                    number("type"),
                    devtype(&uevent),
                    eitri::fs::present(b, dir.join("bridge")),
                    eitri::fs::present(b, dir.join("tun_flags")),
                ),
                addrs,
                mtu: number("mtu"),
                up,
                hint: hint_of(name),
            }
        })
        .collect()
}

/// The `DEVTYPE` a `uevent` file names (empty when it names none).
fn devtype(uevent: &str) -> &str {
    uevent
        .lines()
        .find_map(|l| l.strip_prefix("DEVTYPE="))
        .unwrap_or("")
        .trim()
}

/// The prefix length of an IPv4 netmask.
fn prefix_v4(mask: Ipv4Addr) -> u8 {
    u8::try_from(u32::from(mask).count_ones()).unwrap_or(32)
}

/// The prefix length of an IPv6 netmask.
fn prefix_v6(mask: Ipv6Addr) -> u8 {
    u8::try_from(u128::from(mask).count_ones()).unwrap_or(128)
}

/// Every address row of every interface (`getifaddrs`), up or not.
pub fn os_rows() -> io::Result<Vec<IfRow>> {
    let mut head = std::mem::MaybeUninit::<*mut libc::ifaddrs>::uninit();
    // SAFETY: HEAD is valid for a write; getifaddrs writes it when it returns 0, with a list that freeifaddrs frees
    // below; nothing of it outlives that.
    if unsafe { libc::getifaddrs(head.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: getifaddrs returned 0, so it wrote HEAD (null for an empty list, which the loop handles).
    let head = unsafe { head.assume_init() };
    let mut out = Vec::new();
    let mut p = head;
    while !p.is_null() {
        // SAFETY: P is a node of the list getifaddrs made, alive until freeifaddrs.
        let ifa = unsafe { &*p };
        // SAFETY: ifa_name is the NUL-ended name of the interface.
        let name = unsafe { std::ffi::CStr::from_ptr(ifa.ifa_name) }
            .to_string_lossy()
            .into_owned();
        let flags = ifa.ifa_flags;
        out.push(IfRow {
            name,
            up: flags & (libc::IFF_UP as libc::c_uint) != 0,
            loopback: flags & (libc::IFF_LOOPBACK as libc::c_uint) != 0,
            addr: address(ifa),
        });
        p = ifa.ifa_next;
    }
    // SAFETY: HEAD came from getifaddrs and is freed once.
    unsafe { libc::freeifaddrs(head) };
    Ok(out)
}

/// The IPv4 or IPv6 address of node IFA with its prefix length; none for another family or a node with no address.
fn address(ifa: &libc::ifaddrs) -> Option<NetAddr> {
    if ifa.ifa_addr.is_null() {
        return None;
    }
    // SAFETY: ifa_addr points at a sockaddr; its family says which sockaddr it is.
    let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
    if family == libc::AF_INET {
        // SAFETY: an AF_INET address is a sockaddr_in.
        let sin = unsafe { &*ifa.ifa_addr.cast::<libc::sockaddr_in>() };
        let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
        let prefix = if ifa.ifa_netmask.is_null() {
            32
        } else {
            // SAFETY: the netmask of an AF_INET address is a sockaddr_in too.
            let m = unsafe { &*ifa.ifa_netmask.cast::<libc::sockaddr_in>() };
            prefix_v4(Ipv4Addr::from(u32::from_be(m.sin_addr.s_addr)))
        };
        Some(NetAddr {
            ip: IpAddr::V4(ip),
            prefix,
        })
    } else if family == libc::AF_INET6 {
        // SAFETY: an AF_INET6 address is a sockaddr_in6.
        let sin6 = unsafe { &*ifa.ifa_addr.cast::<libc::sockaddr_in6>() };
        let prefix = if ifa.ifa_netmask.is_null() {
            128
        } else {
            // SAFETY: the netmask of an AF_INET6 address is a sockaddr_in6 too.
            let m = unsafe { &*ifa.ifa_netmask.cast::<libc::sockaddr_in6>() };
            prefix_v6(Ipv6Addr::from(m.sin6_addr.s6_addr))
        };
        Some(NetAddr {
            ip: IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)),
            prefix,
        })
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::net::{NetHint, NetKind};

    fn row(name: &str, up: bool, ip: Option<&str>, prefix: u8) -> IfRow {
        IfRow {
            name: name.into(),
            up,
            loopback: name == "lo",
            addr: ip.map(|ip| NetAddr {
                ip: ip.parse().unwrap(),
                prefix,
            }),
        }
    }

    /// A stand-in `/sys` with interface NAME: its MTU, its link type and its `uevent`, and the marker entries.
    fn iface(
        b: &saman::Blocking,
        sys: &Path,
        name: &str,
        (mtu, arphrd, uevent): (&str, &str, &str),
        markers: &[&str],
    ) {
        let dir = sys.join("class/net").join(name);
        eitri::fs::create_dir_all(b, &dir).unwrap();
        eitri::fs::write(b, dir.join("mtu"), format!("{mtu}\n")).unwrap();
        eitri::fs::write(b, dir.join("type"), format!("{arphrd}\n")).unwrap();
        eitri::fs::write(b, dir.join("uevent"), uevent).unwrap();
        for m in markers {
            eitri::fs::write(b, dir.join(m), "").unwrap();
        }
    }

    // [D] pure: the facts of a host with a wired interface, a tailnet's tunnel and a loopback, from stand-in kernel
    // files and rows: the loopback is none of them, each interface has its kind, MTU, addresses and hint
    #[test]
    fn a_hosts_interfaces_are_read_with_their_kinds_and_mtus() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            iface(b, t.path(), "eth0", ("1500", "1", "DEVTYPE=\n"), &[]);
            iface(
                b,
                t.path(),
                "tailscale0",
                ("1280", "65534", "INTERFACE=tailscale0\n"),
                &["tun_flags"],
            );
            iface(
                b,
                t.path(),
                "wg0",
                ("1420", "65534", "DEVTYPE=wireguard\n"),
                &[],
            );
            let rows = [
                row("lo", true, Some("127.0.0.1"), 8),
                row("eth0", true, Some("192.168.1.20"), 24),
                row("eth0", true, Some("fe80::1"), 64),
                row("tailscale0", true, Some("100.64.1.9"), 32),
                row("wg0", false, None, 0),
            ];
            let got = facts(b, t.path(), &rows);
            let names: Vec<&str> = got.iter().map(|f| f.iface.as_str()).collect();
            assert_eq!(names, ["eth0", "tailscale0", "wg0"]);
            assert_eq!(
                (got[0].kind, got[0].mtu, got[0].up, got[0].addrs.len()),
                (NetKind::Ethernet, 1500, true, 2)
            );
            assert_eq!(got[0].addrs[0].prefix, 24);
            assert_eq!(
                (got[1].kind, got[1].mtu, got[1].hint),
                (NetKind::Tun, 1280, Some(NetHint::Tailscale))
            );
            assert_eq!(
                (got[2].kind, got[2].up, got[2].addrs.len()),
                (NetKind::Wireguard, false, 0)
            );
        })
        .unwrap();
    }

    // [D] pure: an interface the kernel has no files for is still a fact, with MTU 0 and the kind `other`
    #[test]
    fn an_interface_with_no_kernel_files_is_a_fact_with_no_mtu() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let got = facts(b, t.path(), &[row("odd0", true, Some("10.1.1.1"), 8)]);
            assert_eq!(got.len(), 1);
            assert_eq!((got[0].mtu, got[0].kind), (0, NetKind::Other));
        })
        .unwrap();
    }

    // [D] pure: the prefix of a netmask is its number of set bits; DEVTYPE is read from a `uevent`
    #[test]
    fn a_netmask_gives_its_prefix_and_a_uevent_its_devtype() {
        assert_eq!(prefix_v4(Ipv4Addr::new(255, 255, 255, 0)), 24);
        assert_eq!(prefix_v6("ffff:ffff:ffff:ffff::".parse().unwrap()), 64);
        assert_eq!(
            devtype("INTERFACE=wg0\nDEVTYPE=wireguard\nIFINDEX=4\n"),
            "wireguard"
        );
        assert_eq!(devtype("INTERFACE=eth0\n"), "");
    }

    // [D] this host: the rows the OS gives hold the loopback, and the facts hold no loopback
    #[test]
    fn this_hosts_loopback_is_read_and_left_out() {
        saman::entry(|b| {
            let rows = os_rows().unwrap();
            assert!(rows.iter().any(|r| r.loopback), "{rows:?}");
            let got = facts(b, Path::new("/sys"), &rows);
            assert!(got.iter().all(|f| f.iface != "lo"), "{got:?}");
        })
        .unwrap();
    }
}
