//! The owner of a loopback socket: which task of the job listens on an address. A `connect` to the loopback is data
//! between two tasks, so the reducer needs the unit of the listener (docs/develop/njosn.md, "Data between units").
//! The address is looked up in the net tables of the connecting task's network namespace, the socket's inode in the
//! descriptors of the tasks. This costs a scan per loopback `connect`, which is rare beside opens.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::path::Path;

use saman::Blocking;

use crate::event::TaskId;

const CAP: u64 = 8 << 20;

/// The local address and the inode of each row of a net table.
fn rows(text: &str) -> Vec<(SocketAddr, u64)> {
    text.lines()
        .skip(1)
        .filter_map(|l| {
            let f: Vec<&str> = l.split_whitespace().collect();
            let local = f.get(1)?;
            let inode = f.get(9)?.parse().ok()?;
            Some((parse_addr(local)?, inode))
        })
        .collect()
}

/// `0100007F:1F90` or the 32-digit IPv6 form: words in host order.
fn parse_addr(s: &str) -> Option<SocketAddr> {
    let (ip, port) = s.split_once(':')?;
    let port = u16::from_str_radix(port, 16).ok()?;
    let ip = match ip.len() {
        8 => IpAddr::V4(Ipv4Addr::from(
            u32::from_str_radix(ip, 16).ok()?.to_le_bytes(),
        )),
        32 => {
            let mut b = [0u8; 16];
            for i in 0..4 {
                let w = u32::from_str_radix(&ip[8 * i..8 * i + 8], 16).ok()?;
                b[4 * i..4 * i + 4].copy_from_slice(&w.to_le_bytes());
            }
            IpAddr::V6(Ipv6Addr::from(b))
        }
        _ => return None,
    };
    Some(SocketAddr::new(ip, port))
}

/// A socket bound to `bound` takes connections to `addr`: the same port, and the same address or a wildcard.
fn takes(bound: &SocketAddr, addr: &SocketAddr) -> bool {
    bound.port() == addr.port() && (bound.ip() == addr.ip() || bound.ip().is_unspecified())
}

/// The task that owns the socket bound to loopback `addr`, as seen from the network namespace of task `tid`.
pub fn loopback_owner(b: &Blocking, tid: u32, addr: SocketAddr) -> Option<TaskId> {
    let mut inode = None;
    for table in ["tcp", "tcp6", "udp", "udp6"] {
        let p = format!("/proc/{tid}/net/{table}");
        let Ok(text) = eitri::read_string(b, Path::new(&p), CAP) else {
            continue;
        };
        if let Some((_, i)) = rows(&text)
            .into_iter()
            .find(|(a, i)| *i != 0 && takes(a, &addr))
        {
            inode = Some(i);
            break;
        }
    }
    let want = format!("socket:[{}]", inode?);
    for p in eitri::fs::read_dir(b, "/proc").ok()?.flatten() {
        let Some(pid) = p.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
            continue;
        };
        let Ok(fds) = eitri::fs::read_dir(b, format!("/proc/{pid}/fd")) else {
            continue;
        };
        for fd in fds.flatten() {
            if eitri::fs::read_link(b, fd.path()).is_ok_and(|l| l.as_os_str() == want.as_str()) {
                return crate::tasks::id_of(b, pid);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_address_forms_of_proc_net_parse() {
        assert_eq!(
            parse_addr("0100007F:1F90"),
            Some("127.0.0.1:8080".parse().unwrap())
        );
        assert_eq!(
            parse_addr("00000000000000000000000001000000:1F90"),
            Some("[::1]:8080".parse().unwrap())
        );
        assert_eq!(parse_addr("zz"), None);
    }

    #[test]
    fn a_wildcard_listener_takes_a_loopback_connection() {
        let l: SocketAddr = "0.0.0.0:80".parse().unwrap();
        let t: SocketAddr = "127.0.0.1:80".parse().unwrap();
        assert!(takes(&l, &t));
        assert!(!takes(&"127.0.0.1:81".parse().unwrap(), &t));
        assert!(!takes(&"10.0.0.1:80".parse().unwrap(), &t));
    }

    /// This process listens: it is the owner.
    #[test]
    fn a_listening_socket_of_this_process_is_found() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let tid = rustix::thread::gettid().as_raw_nonzero().get() as u32;
        let owner = saman::entry(|b| loopback_owner(b, tid, addr))
            .unwrap()
            .expect("an owner");
        assert_eq!(owner.tgid, std::process::id());
        // no socket is ever in a net table with port 0, so no other process can own this address (another port could be
        // the listener of any process on the machine)
        let other: SocketAddr = "127.0.0.1:0".parse().unwrap();
        assert_eq!(
            saman::entry(|b| loopback_owner(b, tid, other)).unwrap(),
            None
        );
    }
}
