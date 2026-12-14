//! What the web proxies must treat as the host itself, kept live by the hub (docs/develop/hub.md, "The web proxy"):
//! - the host's own addresses ([`HostAddrsWatch`]): every interface's, read with `getifaddrs` at the start and at each
//!   change the kernel announces (every 5 s where it does not); the web policy treats each as loopback, reachable only as
//!   `host.drgnx.internal`;
//! - the hub's own TCP endpoints on the host's loopback ([`NeverSetWatch`]): the gateway's port and every other listener
//!   the hub registers (and on a Mac podman machine's control ports, read every 30 s).  No grant opens these.
//!
//! Every session's web proxy reads the same two sets at each request ([`Nevers`]), so a change reaches them all at
//! once.

use gleipnir::net::policy::{HostAddrs, NeverSet};
use std::collections::BTreeSet;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

/// How often the interfaces are read again where the kernel announces no change (not Linux).
pub const HOST_ADDRS_EVERY: Duration = Duration::from_secs(5);
/// How often podman machine's ports are read again (a Mac).
pub const MACHINE_EVERY: Duration = Duration::from_secs(30);

/// The two sets every web proxy shares, and what keeps them live.
#[derive(Clone, Default)]
pub struct Nevers {
    pub host_addrs: HostAddrsWatch,
    pub never: NeverSetWatch,
}

impl Nevers {
    /// The hub's watches, from now until the hub stops: owners of TREE (the tasks, and the thread that reads the kernel's
    /// announcements), ended by its stop.  Call it inside a tokio runtime.
    pub fn start(&self, b: &saman::Blocking, tree: &saman::tree::Tree) {
        let changes = address_changes(b, tree);
        eykt::clock::spawn_in(
            tree,
            "browser:host-addrs",
            self.host_addrs.clone().run(changes),
        );
        eykt::clock::spawn_in(tree, "browser:nevers", self.never.clone().run());
    }
}

fn read<T>(l: &RwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(|e| e.into_inner())
}

fn write<T>(l: &RwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(|e| e.into_inner())
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    saman::lock(m)
}

/// The host's own addresses, as the web policy reads them.
#[derive(Clone, Default)]
pub struct HostAddrsWatch {
    addrs: Arc<RwLock<HostAddrs>>,
}

impl HostAddrsWatch {
    /// The set the proxies read (`gleipnir::net::proxy::WebState::new`).
    pub fn shared(&self) -> Arc<RwLock<HostAddrs>> {
        self.addrs.clone()
    }

    /// Reads the interfaces once into the shared set; a failure keeps the last set (and is logged).
    pub fn refresh(&self) {
        match interface_addrs() {
            Ok(a) => {
                if *read(&self.addrs) != a {
                    *write(&self.addrs) = a;
                }
            }
            Err(e) => tracing::warn!("cannot read the host's interface addresses: {e}"),
        }
    }

    /// [`Self::refresh`] at the start and at each address change the kernel announces (Linux: a netlink route socket on
    /// the address groups). Without that source (not Linux, or the socket cannot be made) it is [`Self::refresh`] every
    /// [`HOST_ADDRS_EVERY`], for good.
    pub async fn run(self, changes: Changes) {
        self.refresh();
        if let Some(mut changed) = changes {
            while changed.recv().await.is_some() {
                // an interface coming up is several messages: one read
                while changed.try_recv().is_ok() {}
                self.refresh();
            }
            tracing::warn!(
                "the kernel's address announcements ended: the addresses are read on a schedule"
            );
        }
        let mut due = stund::Schedule::every(
            "no kernel announcement of address changes here",
            HOST_ADDRS_EVERY,
        );
        loop {
            due.next().await;
            self.refresh();
        }
    }
}

/// What the kernel announces: a message for each change of an interface's addresses. None where there is no source.
pub type Changes = Option<tokio::sync::mpsc::UnboundedReceiver<()>>;

/// Not Linux: no announcements, the addresses are read on a schedule.
#[cfg(not(target_os = "linux"))]
fn address_changes(_tree: &saman::tree::Tree) -> Changes {
    None
}

/// A message for each change of an interface's addresses (IPv4 and IPv6), from the kernel's route socket; one thread
/// owns the read, and is an owner of TREE: it waits (`poll`) on the socket and on an eventfd the stop writes, so the
/// stop ends it at once, and joins it. None when the socket or the eventfd cannot be made.
#[cfg(target_os = "linux")]
fn address_changes(_b2: &saman::Blocking, tree: &saman::tree::Tree) -> Changes {
    use rustix::net::{AddressFamily, RecvFlags, SocketType, bind, netlink, recv, socket};
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    let fd = socket(
        AddressFamily::NETLINK,
        SocketType::RAW,
        // no protocol: NETLINK_ROUTE
        None,
    )
    .ok()?;
    let groups = (libc::RTMGRP_IPV4_IFADDR | libc::RTMGRP_IPV6_IFADDR) as u32;
    bind(&fd, &netlink::SocketAddrNetlink::new(0, groups)).ok()?;
    // SAFETY: eventfd(2) takes no pointer; the descriptor it returns (when not negative) is ours alone.
    let wake_fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC) };
    if wake_fd < 0 {
        return None;
    }
    // SAFETY: `wake_fd` is a fresh descriptor that nothing else owns.
    let wake = Arc::new(unsafe { OwnedFd::from_raw_fd(wake_fd) });
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    let waiting = wake.clone();
    let thread = saman::spawn_thread("host-addrs", move |_b| {
        let mut buf = [0u8; 4096];
        loop {
            let mut fds = [
                libc::pollfd {
                    fd: fd.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
                libc::pollfd {
                    fd: waiting.as_raw_fd(),
                    events: libc::POLLIN,
                    revents: 0,
                },
            ];
            // SAFETY: FDS is two live `pollfd`s, and both descriptors stay open for the call (this thread holds them).
            let n = unsafe { libc::poll(fds.as_mut_ptr(), 2, -1) };
            if n < 0 {
                if std::io::Error::last_os_error().kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                return;
            }
            // the stop wrote the wake descriptor: the thread ends at once, not at the next message or a poll period
            if fds[1].revents != 0 {
                return;
            }
            if fds[0].revents != 0 {
                match recv(&fd, &mut buf, RecvFlags::empty()) {
                    Ok(_) => {
                        if tx.send(()).is_err() {
                            return;
                        }
                    }
                    Err(rustix::io::Errno::AGAIN | rustix::io::Errno::INTR) => {}
                    Err(_) => return,
                }
            }
        }
    })
    .ok()?;
    tree.blocking(
        saman::tree::Spec::new("browser:host-addrs-thread", saman::tree::Kind::Thread),
        move |b| {
            let one = 1u64.to_ne_bytes();
            // SAFETY: write(2) of eight live bytes to the eventfd, which `wake` keeps open (the thread's copy too).
            unsafe { libc::write(wake.as_raw_fd(), one.as_ptr().cast(), one.len()) };
            annall::done(saman::join(b, thread), "host-addrs");
        },
    );
    Some(rx)
}

/// Every address of every interface (`getifaddrs`), up or not, loopback included.
pub fn interface_addrs() -> io::Result<HostAddrs> {
    let mut head = std::mem::MaybeUninit::<*mut libc::ifaddrs>::uninit();
    // SAFETY: HEAD is valid for a write; getifaddrs writes it when it returns 0, with a list that freeifaddrs frees
    // below; nothing of it outlives that.
    if unsafe { libc::getifaddrs(head.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: getifaddrs returned 0, so it wrote HEAD (null for an empty list, which the loop handles).
    let head = unsafe { head.assume_init() };
    let mut out = BTreeSet::new();
    let mut p = head;
    while !p.is_null() {
        // SAFETY: P is a node of the list getifaddrs made, alive until freeifaddrs.
        let ifa = unsafe { &*p };
        if !ifa.ifa_addr.is_null() {
            // SAFETY: ifa_addr points at a sockaddr; its family says which sockaddr it is.
            let family = i32::from(unsafe { (*ifa.ifa_addr).sa_family });
            if family == libc::AF_INET {
                // SAFETY: an AF_INET address is a sockaddr_in.
                let sin = unsafe { &*ifa.ifa_addr.cast::<libc::sockaddr_in>() };
                out.insert(IpAddr::V4(Ipv4Addr::from(u32::from_be(
                    sin.sin_addr.s_addr,
                ))));
            } else if family == libc::AF_INET6 {
                // SAFETY: an AF_INET6 address is a sockaddr_in6.
                let sin6 = unsafe { &*ifa.ifa_addr.cast::<libc::sockaddr_in6>() };
                out.insert(IpAddr::V6(Ipv6Addr::from(sin6.sin6_addr.s6_addr)));
            }
        }
        p = ifa.ifa_next;
    }
    // SAFETY: HEAD came from getifaddrs and is freed once.
    unsafe { libc::freeifaddrs(head) };
    Ok(HostAddrs(out))
}

/// The hub's own TCP endpoints on the host's loopback.
#[derive(Clone, Default)]
pub struct NeverSetWatch {
    never: Arc<RwLock<NeverSet>>,
    /// The ports of the hub's own loopback listeners (the gateway's among them), as their code registered them.
    held: Arc<Mutex<BTreeSet<u16>>>,
    /// On a Mac, podman machine's control ports (its SSH port and its hypervisor's REST port), as last read (B4).
    machine: Arc<Mutex<BTreeSet<u16>>>,
}

impl NeverSetWatch {
    /// The set the proxies read (`gleipnir::net::proxy::WebState::new`).
    pub fn shared(&self) -> Arc<RwLock<NeverSet>> {
        self.never.clone()
    }

    /// A loopback listener of the hub's on PORT, from now on (the code that binds it registers it).
    pub fn hold(&self, port: u16) {
        lock(&self.held).insert(port);
        self.publish();
    }

    /// The listener on PORT is closed.
    pub fn release(&self, port: u16) {
        lock(&self.held).remove(&port);
        self.publish();
    }

    /// Podman machine's control ports are PORTS from now on, replacing the last ones (a restart that moved a port
    /// releases the old one).
    pub fn set_machine_ports(&self, ports: impl IntoIterator<Item = u16>) {
        *lock(&self.machine) = ports.into_iter().collect();
        self.publish();
    }

    /// On a Mac, reads podman machine's control ports again ([`machine_ports`] over `podman machine inspect` and the
    /// machine's config file); a failed read keeps the last ports.  Elsewhere nothing.
    pub async fn read_machine(&self) {
        #[cfg(target_os = "macos")]
        if let Ok(ports) = read_machine_ports().await {
            self.set_machine_ports(ports);
        }
    }

    fn publish(&self) {
        let loopback_ports: BTreeSet<u16> = lock(&self.held)
            .iter()
            .chain(lock(&self.machine).iter())
            .copied()
            .collect();
        let mut never = write(&self.never);
        if never.loopback_ports != loopback_ports {
            never.loopback_ports = loopback_ports;
        }
    }

    /// [`Self::read_machine`] every [`MACHINE_EVERY`], for good.
    pub async fn run(self) {
        let mut due = stund::Schedule::every(
            "podman machine's control ports have no change event",
            MACHINE_EVERY,
        );
        loop {
            self.read_machine().await;
            due.next().await;
        }
    }
}

/// Podman machine's control ports on the Mac's loopback (B4; S0 Step 8): the SSH port (`SSHConfig.Port` in INSPECT,
/// one machine's `podman machine inspect` entry, else `SSH.Port` in CONFIG) and the hypervisor's REST port, only in
/// the machine's config file CONFIG (`AppleHypervisor.Vfkit.Endpoint` for applehv, `LibKrunHypervisor.KRun.Endpoint`
/// for libkrun: `http://localhost:<port>`).
pub fn machine_ports(
    inspect: &serde_json::Value,
    config: Option<&serde_json::Value>,
) -> villa::Result<Vec<u16>> {
    let port = |v: &serde_json::Value| v.as_u64().and_then(|p| u16::try_from(p).ok());
    let ssh = port(&inspect["SSHConfig"]["Port"])
        .or_else(|| config.and_then(|c| port(&c["SSH"]["Port"])))
        .ok_or_else(|| villa::Error::invalid("podman machine inspect names no SSH port"))?;
    let mut out = vec![ssh];
    if let Some(c) = config {
        for e in [
            &c["AppleHypervisor"]["Vfkit"]["Endpoint"],
            &c["LibKrunHypervisor"]["KRun"]["Endpoint"],
        ] {
            if let Some(p) = e
                .as_str()
                .and_then(|u| u.rsplit(':').next())
                .and_then(|p| p.trim_end_matches('/').parse::<u16>().ok())
            {
                out.push(p);
            }
        }
    }
    out.sort_unstable();
    out.dedup();
    Ok(out)
}

/// `podman machine inspect` of the default machine and its config file (`<ConfigDir.Path>/<Name>.json`), read now.
#[cfg(target_os = "macos")]
async fn read_machine_ports() -> Result<Vec<u16>, String> {
    let out = crate::proc::Command::new("podman")
        .args(["machine", "inspect"])
        .stdin(std::process::Stdio::null())
        .output_async()
        .await
        .map_err(|e| format!("podman machine inspect: {e}"))?;
    let all: serde_json::Value =
        serde_json::from_slice(&out.stdout).map_err(|e| format!("podman machine inspect: {e}"))?;
    let m = all.get(0).unwrap_or(&all);
    let file = m["ConfigDir"]["Path"]
        .as_str()
        .zip(m["Name"].as_str())
        .map(|(d, n)| std::path::Path::new(d).join(format!("{n}.json")));
    let config = match file {
        Some(file) => eitri::fs::read_async(file)
            .await
            .ok()
            .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok()),
        None => None,
    };
    machine_ports(m, config.as_ref())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn machine_ports_reads_ssh_and_rest() {
        let inspect = serde_json::json!({"Name": "podman-machine-default", "SSHConfig": {"Port": 53211},
            "ConfigDir": {"Path": "/machine/applehv"}});
        let applehv = serde_json::json!({"SSH": {"Port": 53211},
            "AppleHypervisor": {"Vfkit": {"Endpoint": "http://localhost:61234"}}});
        assert_eq!(
            machine_ports(&inspect, Some(&applehv)).unwrap(),
            [53211, 61234]
        );
        let libkrun = serde_json::json!({"SSH": {"Port": 53211},
            "LibKrunHypervisor": {"KRun": {"Endpoint": "http://localhost:61999"}}});
        assert_eq!(
            machine_ports(&inspect, Some(&libkrun)).unwrap(),
            [53211, 61999]
        );
        // no inspect port: the config's; no file: the SSH port alone; neither: refused
        assert_eq!(
            machine_ports(&serde_json::json!({}), Some(&applehv)).unwrap(),
            [53211, 61234]
        );
        assert_eq!(machine_ports(&inspect, None).unwrap(), [53211]);
        assert!(machine_ports(&serde_json::json!({}), None).is_err());
    }

    #[test]
    fn a_restart_swaps_the_held_ports() {
        let w = NeverSetWatch::default();
        w.hold(4100);
        w.set_machine_ports([53211, 61234]);
        let ports = |w: &NeverSetWatch| w.shared().read().unwrap().loopback_ports.clone();
        assert_eq!(ports(&w), BTreeSet::from([4100, 53211, 61234]));
        // the machine restarted with a new SSH port: the new pair is held, the old SSH port released
        w.set_machine_ports([53999, 61234]);
        assert_eq!(ports(&w), BTreeSet::from([4100, 53999, 61234]));
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "a Mac with podman machine"]
    fn the_machines_ports_are_held() {
        let w = NeverSetWatch::default();
        saman::block_on_current(w.read_machine());
        let held = w.shared().read().unwrap().loopback_ports.clone();
        assert!(held.len() >= 2, "{held:?}");
    }
    use gleipnir::net::host::parse_target;
    use gleipnir::net::policy::{Judgement, PrivateGrant, PrivateTarget, RefuseWhy, WebCtx, judge};

    #[test]
    fn held_ports_are_never() {
        let w = NeverSetWatch::default();
        w.hold(4100);
        w.hold(43123);
        let shared = w.shared();
        assert_eq!(read(&shared).loopback_ports, BTreeSet::from([4100, 43123]));
        // under a grant for the reserved name on that port, the web policy still refuses it
        let ctx_judge = |port: u16| {
            let t = parse_target(&format!("host.drgnx.internal:{port}")).unwrap();
            let grants = vec![PrivateGrant {
                target: PrivateTarget::HostPort(t.clone()),
                expires: None,
            }];
            let never = read(&shared).clone();
            let ctx = WebCtx {
                web: true,
                deny_hosts: &[],
                grants: &grants,
                now: 0.0,
                host_addrs: &HostAddrs::default(),
                never: &never,
            };
            judge(&t, &[], &ctx)
        };
        for port in [4100, 43123] {
            assert_eq!(
                ctx_judge(port),
                Judgement::Refuse(RefuseWhy::Never),
                "{port}"
            );
        }
        assert!(matches!(ctx_judge(5173), Judgement::Connect(_)));
        // the gateway's listener closes: its port is free to grant again
        w.release(4100);
        assert_eq!(read(&shared).loopback_ports, BTreeSet::from([43123]));
    }

    #[test]
    fn host_addrs_include_every_interface() {
        saman::entry(|b| {
            let a = interface_addrs().unwrap();
            assert!(a.0.contains(&IpAddr::V4(Ipv4Addr::LOCALHOST)), "{:?}", a.0);
            // every IPv6 address the kernel lists (/proc/net/if_inet6: 32 hex digits first on each line)
            if let Ok(text) = eitri::fs::read_to_string(b, "/proc/net/if_inet6") {
                for line in text.lines() {
                    let hex = &line[..32];
                    let v6 = Ipv6Addr::from(u128::from_str_radix(hex, 16).unwrap());
                    assert!(a.0.contains(&IpAddr::V6(v6)), "{v6} not in {:?}", a.0);
                }
            }
            // and the watch publishes them
            let w = HostAddrsWatch::default();
            w.refresh();
            assert_eq!(*read(&w.shared()), a);
        })
        .unwrap();
    }

    /// The number of `poll` where the platform has one (aarch64 has `ppoll` only).
    #[cfg(target_arch = "x86_64")]
    fn poll_number() -> Option<i64> {
        Some(libc::SYS_poll)
    }

    #[cfg(all(target_os = "linux", not(target_arch = "x86_64")))]
    fn poll_number() -> Option<i64> {
        None
    }

    /// The syscall the thread `host-addrs` is blocked in, as the kernel says (`/proc/self/task/TID/syscall`): its number and
    /// the six arguments; none while the thread runs, is in no syscall, or is not there yet.
    #[cfg(target_os = "linux")]
    fn host_addrs_syscall(b: &saman::Blocking) -> Option<(i64, Vec<u64>)> {
        let tasks = eitri::fs::read_dir(b, "/proc/self/task").ok()?;
        for task in tasks.flatten() {
            let dir = task.path();
            let name = eitri::fs::read_to_string(b, dir.join("comm")).ok()?;
            if name.trim() != "host-addrs" {
                continue;
            }
            let text = eitri::fs::read_to_string(b, dir.join("syscall")).ok()?;
            let mut words = text.split_whitespace();
            let number: i64 = words.next()?.parse().ok()?;
            if number < 0 {
                return None;
            }
            let args = words
                .take(6)
                .map(|w| u64::from_str_radix(w.trim_start_matches("0x"), 16))
                .collect::<Result<Vec<u64>, _>>()
                .ok()?;
            return (args.len() == 6).then_some((number, args));
        }
        None
    }

    /// The thread that reads the kernel's address announcements ends when the tree's stop asks, at once: a hub restart
    /// waits for the old hub's end, so a stop that waited a poll period (up to 200 ms) made the next hub meet "another
    /// hub serves here". No clock: the kernel says what the blocked thread waits in (`/proc/self/task/TID/syscall`), and it
    /// is a `poll` (or `ppoll`) with an infinite timeout, so no period exists; then five stops end clean. (A wall-time
    /// bound on the stop failed at 100.08 ms under load.)
    #[cfg(target_os = "linux")]
    #[test]
    fn the_address_thread_ends_at_the_stop_not_at_a_poll_period() {
        saman::entry(|b| {
            use saman::tree::{Mode, Tree};
            saman::block_on_current(async {
                for round in 0..5 {
                    let tree = Tree::new("test-nevers", Mode::InOrder);
                    let changes = address_changes(b, &tree);
                    assert!(changes.is_some(), "no route socket in this environment");
                    if round == 0 {
                        // the thread is in its wait once it shows a syscall: read again each time this thread yields
                        // the processor (no sleep), bounded by a count
                        let mut blocked = None;
                        for _ in 0..1_000_000 {
                            blocked = host_addrs_syscall(b);
                            if blocked.is_some() {
                                break;
                            }
                            std::thread::yield_now();
                        }
                        let (number, args) = blocked.expect("the thread blocks in a syscall");
                        // `poll(fds, n, -1)`: the timeout is the third argument, an `int` (-1: its low 32 bits all set);
                        // `ppoll(fds, n, NULL, ..)` (the only one on aarch64): the third is the timespec pointer, null
                        let is_poll = poll_number() == Some(number);
                        let is_ppoll = number == libc::SYS_ppoll;
                        assert!(
                            is_poll || is_ppoll,
                            "blocked in syscall {number}, not a poll"
                        );
                        if is_poll {
                            assert_eq!(args[2] as u32, u32::MAX, "poll has a timeout: {args:x?}");
                        } else {
                            assert_eq!(args[2], 0, "ppoll has a timeout: {args:x?}");
                        }
                    }
                    // the stop wakes it by its descriptor and joins it: every owner ends clean, whatever the load
                    let ends = tree.stop(&saman::Cancel::new()).await;
                    assert!(
                        ends.iter().all(|(_, e)| e.is_clean()),
                        "round {round}: {ends:?}"
                    );
                }
            });
        })
        .unwrap();
    }
}
