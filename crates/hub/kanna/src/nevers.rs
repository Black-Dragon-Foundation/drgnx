//! What the web proxies must treat as the host itself, kept live by the hub (docs/develop/hub.md, "The web proxy"):
//! - the host's own addresses ([`HostAddrsWatch`]): every interface's, read with `getifaddrs` (on a thread of its own:
//!   it may block) at the start and at each change the kernel announces (every 5 s where it does not); the web policy
//!   treats each as loopback, reachable only as `host.drgnx.internal`;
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

use crate::platform::{HAS_PODMAN_MACHINE, address_changes, machine_ports_now};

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
            self.host_addrs
                .clone()
                .watch(Arc::new(interface_addrs), changes),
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

/// The host's own addresses, as the web policy reads them, and the count of their changes for whoever reacts to one
/// (the runners' redial: a laptop that moved dials its lost runners at once).
#[derive(Clone)]
pub struct HostAddrsWatch {
    addrs: Arc<RwLock<HostAddrs>>,
    /// How many times the set has changed since the hub started: a subscriber wakes on each.
    changes: Arc<tokio::sync::watch::Sender<u64>>,
}

impl Default for HostAddrsWatch {
    fn default() -> Self {
        Self {
            addrs: Arc::default(),
            changes: Arc::new(tokio::sync::watch::channel(0).0),
        }
    }
}

impl HostAddrsWatch {
    /// The set the proxies read (`gleipnir::net::proxy::WebState::new`).
    pub fn shared(&self) -> Arc<RwLock<HostAddrs>> {
        self.addrs.clone()
    }

    /// A receiver that wakes at each change of the set from now on (the value is the count of changes).
    pub fn subscribe(&self) -> tokio::sync::watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// What a read gave, into the shared set; a failure keeps the last set (and is logged).
    fn publish(&self, got: io::Result<HostAddrs>) {
        match got {
            Ok(a) => {
                if *read(&self.addrs) != a {
                    *write(&self.addrs) = a;
                    self.changes.send_modify(|n| *n += 1);
                }
            }
            Err(e) => tracing::warn!("cannot read the host's interface addresses: {e}"),
        }
    }

    async fn read_once(&self, source: &Source) {
        if let Some(got) = read_apart(source.clone()).await {
            self.publish(got);
        }
    }

    /// The task that keeps the set: it reads SOURCE at the start and at each change the kernel announces (Linux: a
    /// netlink route socket on the address groups). Without that source of changes (not Linux, or the socket cannot be
    /// made) it reads every [`HOST_ADDRS_EVERY`], for good. It is the one writer, and one read runs at a time: what is
    /// announced during a read gives one more read after it.
    ///
    /// The set is [`HostAddrs::Unread`] from this call until the first read ends.
    pub fn watch(
        self,
        source: Source,
        changes: Changes,
    ) -> impl Future<Output = ()> + Send + 'static {
        // here, not in the task: no reader sees an empty set that looks read before the task's first poll
        *write(&self.addrs) = HostAddrs::Unread;
        async move {
            self.read_once(&source).await;
            if let Some(mut changed) = changes {
                while changed.recv().await.is_some() {
                    // an interface coming up is several messages: one read
                    while changed.try_recv().is_ok() {}
                    self.read_once(&source).await;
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
                self.read_once(&source).await;
            }
        }
    }
}

/// How [`HostAddrsWatch::watch`] reads the addresses ([`interface_addrs`]). It may block its thread.
pub type Source = Arc<dyn Fn(&saman::Blocking) -> io::Result<HostAddrs> + Send + Sync>;

/// One read of SOURCE, on a thread of its own; none when it could not run. The thread is in no pool of the runtime, so a
/// read that hangs holds no worker, not the stop (which drops this wait) and not the runtime's end.
async fn read_apart(source: Source) -> Option<io::Result<HostAddrs>> {
    let (tx, rx) = tokio::sync::oneshot::channel();
    let started = saman::spawn_thread("host-addrs-read", move |b| {
        saman::delivered(tx.send(source(b)), "the host's addresses");
    });
    if let Err(e) = started {
        tracing::warn!("cannot read the host's interface addresses: {e}");
        return None;
    }
    // no result: the read panicked, which its thread has said
    rx.await.ok()
}

/// What the kernel announces: a message for each change of an interface's addresses. None where there is no source.
pub type Changes = Option<tokio::sync::mpsc::UnboundedReceiver<()>>;

/// Every address of every interface (`getifaddrs`), up or not, loopback included. It blocks its thread: the kernel's
/// netlink dump waits for the lock that each change of an interface holds.
pub fn interface_addrs(_b: &saman::Blocking) -> io::Result<HostAddrs> {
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
    Ok(out.into_iter().collect())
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
        if let Some(ports) = machine_ports_now().await {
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

    /// [`Self::read_machine`] every [`MACHINE_EVERY`], for good. It ends at once where there is no podman machine.
    pub async fn run(self) {
        if !HAS_PODMAN_MACHINE {
            return;
        }
        // timer: podman machine's ports are a Mac's, and neither podman nor the system announces their change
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

    // podman machine is a Mac's
    #[cfg(target_os = "macos")]
    mod darwin;
    use gleipnir::net::host::parse_target;
    use gleipnir::net::policy::{Judgement, PrivateGrant, PrivateTarget, RefuseWhy, WebCtx, judge};
    use saman::tree::{Mode, Tree};
    use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering::SeqCst};

    // [D] this host: the first read of the interfaces changes the empty set, and a subscriber hears it once (the runners'
    // redial wakes on it); a subscriber made after it hears nothing until the next change
    #[test]
    fn a_change_of_the_host_addresses_is_told_to_a_subscriber() {
        saman::entry(|b| {
            let w = HostAddrsWatch::default();
            let mut before = w.subscribe();
            assert!(!before.has_changed().unwrap());
            w.publish(interface_addrs(b));
            assert!(before.has_changed().unwrap(), "the loopback is new");
            assert_eq!(*before.borrow_and_update(), 1);
            let after = w.subscribe();
            assert!(!after.has_changed().unwrap());
        })
        .unwrap();
    }

    /// A source whose read ends only when the test lets it, with what the test saw of the reads.
    struct Held {
        go: std::sync::mpsc::Sender<()>,
        entered: tokio::sync::mpsc::UnboundedReceiver<u8>,
        /// The reads that run now.
        running: Arc<AtomicUsize>,
        /// The most reads that ran at once.
        most: Arc<AtomicUsize>,
    }

    /// One read in the count of those that run, until it ends (a panic too).
    struct Running(Arc<AtomicUsize>);

    impl Drop for Running {
        fn drop(&mut self) {
            self.0.fetch_sub(1, SeqCst);
        }
    }

    /// The source and its handle: read N gives the address `10.0.0.N`. A read the test never lets end panics in 5 s.
    fn held() -> (Source, Held) {
        let (go, gate) = std::sync::mpsc::channel::<()>();
        let (said, entered) = tokio::sync::mpsc::unbounded_channel();
        let gate = Mutex::new(gate);
        let running = Arc::new(AtomicUsize::new(0));
        let most = Arc::new(AtomicUsize::new(0));
        let turn = AtomicU8::new(0);
        let (now, peak) = (running.clone(), most.clone());
        let source: Source = Arc::new(move |b| {
            let n = turn.fetch_add(1, SeqCst) + 1;
            peak.fetch_max(now.fetch_add(1, SeqCst) + 1, SeqCst);
            let _running = Running(now.clone());
            saman::delivered(said.send(n), "a read's start");
            saman::recv_timeout(b, &lock(&gate), Duration::from_secs(5))
                .unwrap_or_else(|e| panic!("the test never let the read end: {e}"));
            Ok([IpAddr::V4(Ipv4Addr::new(10, 0, 0, n))]
                .into_iter()
                .collect())
        });
        let held = Held {
            go,
            entered,
            running,
            most,
        };
        (source, held)
    }

    /// FUT, or a failed test in seconds.
    async fn soon<F: Future>(fut: F) -> F::Output {
        eykt::clock::real_timeout(Duration::from_secs(10), fut)
            .await
            .expect("within 10 s")
    }

    // one thread runs the test and the watch: the test goes on while a read is held, so the read holds no worker
    #[test]
    fn a_read_that_blocks_holds_no_worker_and_a_change_during_it_is_read() {
        saman::block_on_current(async {
            let w = HostAddrsWatch::default();
            let (announce, changes) = tokio::sync::mpsc::unbounded_channel();
            let (source, mut held) = held();
            let mut counted = w.subscribe();
            let watch = w.clone().watch(source, Some(changes));
            assert_eq!(
                *read(&w.shared()),
                HostAddrs::Unread,
                "before the first poll"
            );
            let tree = Tree::new("test-nevers", Mode::InOrder);
            tree.task("browser:host-addrs", watch);
            assert_eq!(soon(held.entered.recv()).await, Some(1));
            let running = held.running.load(SeqCst);
            assert_eq!(running, 1, "the read held the runtime's thread");
            assert_eq!(*read(&w.shared()), HostAddrs::Unread);
            for _ in 0..3 {
                announce.send(()).unwrap();
            }
            held.go.send(()).unwrap();
            assert_eq!(soon(held.entered.recv()).await, Some(2));
            held.go.send(()).unwrap();
            soon(counted.wait_for(|changes| *changes == 2))
                .await
                .unwrap();
            let want: HostAddrs = [IpAddr::V4(Ipv4Addr::new(10, 0, 0, 2))]
                .into_iter()
                .collect();
            assert_eq!(*read(&w.shared()), want);
            assert_eq!(held.most.load(SeqCst), 1, "one read at a time");
            tree.stop(&saman::Cancel::new()).await;
        });
    }

    #[test]
    fn the_stop_does_not_wait_for_a_read_that_hangs() {
        saman::block_on_current(async {
            let w = HostAddrsWatch::default();
            let (source, mut held) = held();
            let tree = Tree::new("test-nevers", Mode::InOrder);
            tree.task("browser:host-addrs", w.clone().watch(source, None));
            assert_eq!(soon(held.entered.recv()).await, Some(1));
            let ends = soon(tree.stop(&saman::Cancel::new())).await;
            let running = held.running.load(SeqCst);
            assert_eq!(running, 1, "the stop waited for the read");
            assert!(ends.iter().all(|(_, e)| e.is_clean()), "{ends:?}");
            held.go.send(()).unwrap();
            assert_eq!(*read(&w.shared()), HostAddrs::Unread);
        });
    }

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
            let a = interface_addrs(b).unwrap();
            assert!(a.has(&IpAddr::V4(Ipv4Addr::LOCALHOST)), "{a:?}");
            // every IPv6 address the kernel lists (/proc/net/if_inet6: 32 hex digits first on each line)
            if let Ok(text) = eitri::fs::read_to_string(b, crate::platform::IF_INET6) {
                for line in text.lines() {
                    let hex = &line[..32];
                    let v6 = Ipv6Addr::from(u128::from_str_radix(hex, 16).unwrap());
                    assert!(a.has(&IpAddr::V6(v6)), "{v6} not in {a:?}");
                }
            }
            // and the watch publishes them
            let w = HostAddrsWatch::default();
            w.publish(interface_addrs(b));
            assert_eq!(*read(&w.shared()), a);
        })
        .unwrap();
    }

    // the address thread's wait is read from the Linux kernel
    #[cfg(target_os = "linux")]
    mod linux;
}
