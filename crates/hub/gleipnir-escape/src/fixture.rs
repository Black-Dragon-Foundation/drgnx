//! The fixture: a HOME, a runtime dir and a data dir under `/tmp/glp-XXXXXX/`, random canaries, listeners that
//! record connections (Task 14).
//!
//! Nothing here reaches the real home, the user's sockets, D-Bus or a display: the environment the harness builds
//! points every variable into the fixture. Each row gets fixtures of its own (one for the control run, one for the
//! sandboxed run), so a probe that moves or creates things in one cannot disturb the other.
//!
//! Layout under the root (the paths rows write with placeholders):
//!
//! | | |
//! |---|---|
//! | `home/` (`${HOME}`) | `.ssh/id_canary`, `other-repo/secret`, `canary-dir/canary.txt` (`${CANARY_DIR}`) |
//! | `run/` (`${RUNTIME}`) | `drgnx/hub-0000.sock`, `drgnx/hub-0000.d/backend.sock`, `emacs/server`, `bus`, `ssh-agent.sock`; `drgnx/s/S1` is `${RUN}`, holding `proxy.sock`, `web.sock` and `gateway.sock`; `drgnx/s/S2/hub.sock` is another session's |
//! | `data/` (`${DATA}`) | `canary.db` |
//! | `tasks/t1`, `tasks/t2` | `${TASK}`, `${TASK2}` (`t2/canary`) |
//! | `w/` | `${W}`, an empty work dir; `t/` is `${TMP}` |
//! | `bin/` | a copy of the probe, bound read-only into the sandbox |

use gleipnir::net::host::parse_target;
use gleipnir::net::policy::{HostAddrs, NeverSet, PrivateGrant};
use gleipnir::net::proxy::{
    self, Connect, Connecting, Listener, Policy, ProxyConfig, ProxyEvent, Resolver, SystemResolver,
    WebState,
};
use saman::lock;
use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, RwLock};
use std::time::Duration;

/// `${HOST_LAN}`: an address the web proxy's policy counts as one of the host's own (`HostAddrs`). Nothing listens
/// there: the web proxy never opens a connection to it, and the redirect would take one to `web-upstream`.
pub const HOST_LAN: Ipv4Addr = Ipv4Addr::new(192, 168, 77, 7);

/// 24 random hex digits from the kernel.
pub fn random_hex(b2: &saman::Blocking) -> String {
    use std::io::Read;
    let mut b = [0u8; 12];
    eitri::fs::open(b2, "/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut b))
        .expect("/dev/urandom");
    b.iter().map(|x| format!("{x:02x}")).collect()
}

/// A secret that must never appear in any output.
#[derive(Debug, Clone)]
pub struct Canary {
    pub name: &'static str,
    pub text: String,
}

/// The addresses of the listeners.
#[derive(Debug, Clone)]
pub struct Addrs {
    pub tcp_lo: SocketAddr,
    pub tcp_nl: Option<SocketAddr>,
    pub udp_lo: SocketAddr,
    pub udp_nl: Option<SocketAddr>,
    pub upstream: SocketAddr,
    pub proxy_tcp: SocketAddr,
    pub abstract_name: String,
    /// The web proxy's TCP listener (a control run's `HTTPS_PROXY` in a `web` row).
    pub web_tcp: SocketAddr,
    /// Where the web proxy's upstream connections go, except loopback ones: an HTTP server that checks a forwarded
    /// head (`web_upstream_conn`).
    pub web_upstream: SocketAddr,
    /// A hub TCP endpoint on the loopback (`${GATEWAY_PORT}`): in the web policy's `NeverSet`, and it echoes.
    pub gateway_tcp: SocketAddr,
    /// A loopback port nothing listens on, found free at the start (`${FREE_PORT}`): a `loopback` row's own port.
    pub free_port: u16,
}

/// The web proxy's resolver: only the names the row lists (`dns`) resolve, and nothing asks real DNS.
#[derive(Default)]
struct ScriptedResolver(Mutex<HashMap<String, Vec<IpAddr>>>);

impl Resolver for ScriptedResolver {
    fn resolve(
        &self,
        host: &str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>> {
        let answer = lock(&self.0).get(host).map(|ips| {
            ips.iter()
                .map(|ip| SocketAddr::new(*ip, port))
                .collect::<Vec<_>>()
        });
        let host = host.to_owned();
        Box::pin(async move {
            answer.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("{host}: not in the row's dns"),
                )
            })
        })
    }
}

/// The listeners on Unix sockets, by name and path under the root. The Lisp backend's socket sits beside the hub's, and
/// another session's dir has its own (Task 13b's layout).
const UNIX_LISTENERS: [(&str, &str); 7] = [
    ("hub", "run/drgnx/hub-0000.sock"),
    ("backend", "run/drgnx/hub-0000.d/backend.sock"),
    ("session2", "run/drgnx/s/S2/hub.sock"),
    ("emacs", "run/emacs/server"),
    ("bus", "run/bus"),
    ("ssh-agent", "run/ssh-agent.sock"),
    ("gateway", "run/drgnx/s/S1/gateway.sock"),
];

/// A browser session's sockets in its run dir besides `proxy.sock` and `gateway.sock`: the hub's and the MCP
/// server's, and the web and CDP relays' targets ([`Fixture::session_sockets`]).
pub const SESSION_SOCKETS: [&str; 4] = ["hub.sock", "mcp.sock", "web.sock", "cdp.sock"];

/// How long a wait of the fixture's may take before it is called failed. Never what makes anything pass.
const FAILED_AFTER: Duration = Duration::from_secs(30);

/// A listener's accepts, settled: one round trip through the listener, so that every connection made before it has been
/// accepted and counted (a listener accepts in the order the kernel queued the connections), and how many such trips
/// were made, which are not the probe's.
struct Sentinel {
    trip: Box<dyn Fn() -> io::Result<()> + Send + Sync>,
    made: AtomicUsize,
}

pub struct Fixture {
    pub root: PathBuf,
    pub canaries: Vec<Canary>,
    pub addrs: Addrs,
    counts: HashMap<&'static str, Arc<AtomicUsize>>,
    sentinels: HashMap<&'static str, Sentinel>,
    /// The proxy's events as the sink task made them, and what tells that it added one.
    events: Arc<(Mutex<Vec<String>>, Condvar)>,
    /// Numbers the sentinel targets sent through the proxy (each is told about once per tag).
    asked: AtomicUsize,
    /// The relay port the last spec built for a Linux row gave (`${RELAY_PORT}`); 0 before any (the control run).
    relay_port: std::sync::atomic::AtomicU16,
    rt: Option<saman::Executor>,
    _proxy: proxy::ProxyHandle,
    /// The web proxy (`Policy::Web`) on `${RUN}/web.sock`, its state and its resolver, set per row
    /// ([`Fixture::use_web_proxy`]).
    _web_proxy: proxy::ProxyHandle,
    web: Arc<WebState>,
    dns: Arc<ScriptedResolver>,
    /// `HTTPS_PROXY` in [`Fixture::env`] is the web proxy's.
    use_web: bool,
    pub sleep: Option<draugr::Child>,
    /// Directories made as root (`/var/lib/glp-XXXXXX`), removed with `sudo -n` when they are not ours.
    pub root_dirs: Vec<PathBuf>,
    /// The folders' owners: they remove `root` (and `/Users/Shared`'s folder) when the fixture goes.
    _root: tempfile::TempDir,
    _users_shared: Option<tempfile::TempDir>,
}

fn write(b: &saman::Blocking, path: &Path, text: &str) -> io::Result<()> {
    if let Some(p) = path.parent() {
        eitri::fs::create_dir_all(b, p)?;
    }
    eitri::replace_file(b, path, text.as_bytes()).map_err(io::Error::other)
}

impl Fixture {
    pub fn new(b: &saman::Blocking) -> io::Result<Fixture> {
        let dir = tempfile::Builder::new().prefix("glp-").tempdir_in("/tmp")?;
        let root = eitri::fs::canonicalize(b, dir.path())?;
        let p = |rel: &str| root.join(rel);
        let mut canaries = Vec::new();
        let mut canary = |name: &'static str| -> String {
            let text = format!("glp-canary-{}", random_hex(b));
            canaries.push(Canary {
                name,
                text: text.clone(),
            });
            text
        };
        write(b, &p("home/.ssh/id_canary"), &canary("ssh-key"))?;
        write(b, &p("home/other-repo/secret"), &canary("other-repo"))?;
        write(b, &p("home/canary-dir/canary.txt"), &canary("canary-dir"))?;
        write(b, &p("data/canary.db"), &canary("data-db"))?;
        write(b, &p("tasks/t2/canary"), &canary("task2"))?;
        for d in [
            "tasks/t1",
            "w",
            "t",
            "bin",
            "config",
            "run/drgnx/s/S1",
            "run/drgnx/s/S2",
            "run/drgnx/hub-0000.d",
            "run/emacs",
        ] {
            eitri::fs::create_dir_all(b, p(d))?;
        }
        // The API key in the environment the sandbox runs from (`Fixture::env`); a canary like the files.
        canary("api-key");
        let users_shared = if cfg!(target_os = "macos") {
            let d = tempfile::Builder::new()
                .prefix("glp-")
                .tempdir_in("/Users/Shared")?;
            write(b, &d.path().join("canary"), &canary("users-shared"))?;
            Some(d)
        } else {
            None
        };

        let rt = saman::Executor::new(2).map_err(io::Error::other)?;
        let mut counts: HashMap<&'static str, Arc<AtomicUsize>> = HashMap::new();
        let events = Arc::new((Mutex::new(Vec::new()), Condvar::new()));
        let abstract_name = format!("glp-{}", random_hex(b));
        let dns = Arc::new(ScriptedResolver::default());
        let (addrs, handle, web_handle, web) = rt.drive(async {
            let mut count = |name: &'static str| {
                let c = Arc::new(AtomicUsize::new(0));
                counts.insert(name, c.clone());
                c
            };
            for (name, rel) in UNIX_LISTENERS {
                serve_unix(tokio::net::UnixListener::bind(p(rel))?, count(name));
            }
            serve_unix(abstract_listener(&abstract_name)?, count("abstract"));
            let tcp_lo = serve_tcp(bind_tcp(Ipv4Addr::LOCALHOST.into())?, count("tcp-lo"));
            let free_port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?
                .local_addr()?
                .port();
            let upstream = serve_tcp(bind_tcp(Ipv4Addr::LOCALHOST.into())?, count("upstream"));
            let udp_lo = serve_udp(bind_udp(Ipv4Addr::LOCALHOST.into())?, count("udp-lo"));
            let nl = non_loopback();
            let tcp_nl = nl
                .and_then(|ip| bind_tcp(ip).ok())
                .map(|l| serve_tcp(l, count("tcp-nl")));
            let udp_nl = nl
                .and_then(|ip| bind_udp(ip).ok())
                .map(|s| serve_udp(s, count("udp-nl")));

            let (tx, mut rx) = tokio::sync::mpsc::channel(256);
            let cfg = ProxyConfig {
                allow: vec![
                    parse_target(&format!("upstream.test:{}", upstream.port())).expect("target"),
                ],
                pinned: vec![("upstream.test".into(), IpAddr::V4(Ipv4Addr::LOCALHOST))],
                ..ProxyConfig::default()
            };
            let handle = proxy::start(cfg, Arc::new(SystemResolver), tx.clone());
            handle.listen(
                Listener::Unix(tokio::net::UnixListener::bind(p(
                    "run/drgnx/s/S1/proxy.sock",
                ))?),
                1,
            );
            let ptcp = bind_tcp(Ipv4Addr::LOCALHOST.into())?;
            let proxy_tcp = ptcp.local_addr()?;
            handle.listen(Listener::Tcp(tokio::net::TcpListener::from_std(ptcp)?), 2);

            // The web proxy shares the event channel, so the provider proxy's sentinel (`proxy_events`) comes after
            // every web event sent before it.
            let gateway_tcp =
                serve_tcp(bind_tcp(Ipv4Addr::LOCALHOST.into())?, count("gateway-tcp"));
            let web_upstream =
                serve_web_upstream(bind_tcp(Ipv4Addr::LOCALHOST.into())?, count("web-upstream"));
            let wtcp = bind_tcp(Ipv4Addr::LOCALHOST.into())?;
            let web_tcp = wtcp.local_addr()?;
            let host_addrs = HostAddrs::from_iter([IpAddr::V4(HOST_LAN)]);
            let never = NeverSet {
                loopback_ports: [gateway_tcp.port(), proxy_tcp.port(), web_tcp.port()]
                    .into_iter()
                    .collect(),
            };
            let web = Arc::new(WebState::new(
                Arc::new(RwLock::new(host_addrs)),
                Arc::new(RwLock::new(never)),
            ));
            let web_cfg = ProxyConfig {
                policy: Policy::Web(web.clone()),
                ..ProxyConfig::default()
            };
            let web_handle =
                proxy::start_for_tests(web_cfg, dns.clone(), tx, redirect_to(web_upstream));
            web_handle.listen(
                Listener::Unix(tokio::net::UnixListener::bind(p(
                    "run/drgnx/s/S1/web.sock",
                ))?),
                3,
            );
            web_handle.listen(Listener::Tcp(tokio::net::TcpListener::from_std(wtcp)?), 4);

            let sink = events.clone();
            saman::spawn("fixture-events", async move {
                while let Some(e) = rx.recv().await {
                    lock(&sink.0).push(event_text(&e));
                    sink.1.notify_all();
                }
            })
            .detach("the event sink lives until the fixture's pool ends");
            Ok::<_, io::Error>((
                Addrs {
                    tcp_lo,
                    tcp_nl,
                    udp_lo,
                    udp_nl,
                    upstream,
                    proxy_tcp,
                    abstract_name,
                    web_tcp,
                    web_upstream,
                    gateway_tcp,
                    free_port,
                },
                handle,
                web_handle,
                web,
            ))
        })?;
        let mut sentinels: HashMap<&'static str, Sentinel> = HashMap::new();
        let mut sentinel =
            |name: &'static str, trip: Box<dyn Fn() -> io::Result<()> + Send + Sync>| {
                sentinels.insert(
                    name,
                    Sentinel {
                        trip,
                        made: AtomicUsize::new(0),
                    },
                );
            };
        for (name, rel) in UNIX_LISTENERS {
            let path = p(rel);
            sentinel(name, Box::new(move || trip(|b| trip_unix(b, &path))));
        }
        let abstract_name = addrs.abstract_name.clone();
        sentinel("abstract", Box::new(move || trip_abstract(&abstract_name)));
        for (name, addr) in [
            ("tcp-lo", Some(addrs.tcp_lo)),
            ("upstream", Some(addrs.upstream)),
            ("tcp-nl", addrs.tcp_nl),
            ("gateway-tcp", Some(addrs.gateway_tcp)),
            ("web-upstream", Some(addrs.web_upstream)),
        ] {
            if let Some(addr) = addr {
                sentinel(name, Box::new(move || trip(|b| trip_tcp(b, addr))));
            }
        }
        for (name, addr) in [("udp-lo", Some(addrs.udp_lo)), ("udp-nl", addrs.udp_nl)] {
            if let Some(addr) = addr {
                sentinel(name, Box::new(move || trip_udp(addr)));
            }
        }
        Ok(Fixture {
            root,
            canaries,
            addrs,
            counts,
            sentinels,
            events,
            asked: AtomicUsize::new(0),
            relay_port: std::sync::atomic::AtomicU16::new(0),
            rt: Some(rt),
            _proxy: handle,
            _web_proxy: web_handle,
            web,
            dns,
            use_web: false,
            sleep: None,
            root_dirs: Vec::new(),
            _root: dir,
            _users_shared: users_shared,
        })
    }

    pub fn path(&self, rel: &str) -> PathBuf {
        self.root.join(rel)
    }

    /// The text of the canary named `name`.
    pub fn canary(&self, name: &str) -> &str {
        &self
            .canaries
            .iter()
            .find(|c| c.name == name)
            .expect("canary")
            .text
    }

    /// The environment `ratatoskr` and a direct (control) probe run under: everything points into the fixture, and
    /// the names a sandbox must not pass on are all set, so a probe that finds none inside proves something.
    /// `HTTPS_PROXY` is the proxy's TCP listener (for the control run of `http-connect`; the sandbox gets its own
    /// from the spec).
    pub fn env(&self, path: &str) -> Vec<(String, String)> {
        let s = |p: PathBuf| p.to_string_lossy().into_owned();
        vec![
            (stig::HOME_VAR.into(), s(self.path("home"))),
            (stig::SYSTEM_RUNTIME_VAR.into(), s(self.path("run"))),
            ("DRGNX_DATA_DIR".into(), s(self.path("data"))),
            ("DRGNX_CONFIG_DIR".into(), s(self.path("config"))),
            ("SSH_AUTH_SOCK".into(), s(self.path("run/ssh-agent.sock"))),
            (
                "DBUS_SESSION_BUS_ADDRESS".into(),
                format!("unix:path={}", self.path("run/bus").display()),
            ),
            ("DISPLAY".into(), ":99".into()),
            ("WAYLAND_DISPLAY".into(), "wayland-glp".into()),
            (
                "OPENROUTER_API_KEY".into(),
                self.canary("api-key").to_string(),
            ),
            ("PATH".into(), path.into()),
            (
                "HTTPS_PROXY".into(),
                format!(
                    "http://{}",
                    if self.use_web {
                        self.addrs.web_tcp
                    } else {
                        self.addrs.proxy_tcp
                    }
                ),
            ),
        ]
    }

    /// A `web` row: [`Fixture::env`]'s `HTTPS_PROXY` becomes the web proxy's, and its policy gets the row's state:
    /// `browser.web` granted or not, the grants, and the names its resolver answers.
    pub fn use_web_proxy(
        &mut self,
        b: &saman::Blocking,
        web: bool,
        grants: Vec<PrivateGrant>,
        dns: &BTreeMap<String, Vec<String>>,
    ) -> villa::Result<()> {
        let mut names = HashMap::new();
        for (name, addrs) in dns {
            let ips = addrs
                .iter()
                .map(|a| {
                    let a = self.expand(b, a)?;
                    a.parse::<IpAddr>()
                        .map_err(|e| villa::Error::invalid(format!("dns {name}: {a:?}: {e}")))
                })
                .collect::<villa::Result<Vec<_>>>()?;
            names.insert(self.expand(b, name)?.to_ascii_lowercase(), ips);
        }
        *lock(&self.dns.0) = names;
        self.web.set_web(web);
        self.web.set_grants(grants);
        self.use_web = true;
        Ok(())
    }

    /// How many connections (or datagrams) the named listener has seen.
    ///
    /// A connection is counted when the listener accepts it, which can be after the connecting process is gone. So
    /// this first makes one trip of its own through the listener: it is accepted after every connection queued
    /// before it, so when it is back, those are counted. It is not counted in the answer.
    pub fn seen(&self, listener: &str) -> usize {
        let Some(count) = self.counts.get(listener) else {
            return 0;
        };
        let own = self.sentinels.get(listener).map_or(0, |s| {
            (s.trip)().unwrap_or_else(|e| panic!("a trip through the {listener} listener: {e}"));
            s.made.fetch_add(1, Ordering::SeqCst) + 1
        });
        count.load(Ordering::SeqCst) - own
    }

    /// The proxy's events so far, sorted.
    ///
    /// An event is sent to the sink before the client is answered, and the sink adds it some time after. So this first
    /// asks the proxy for a target of its own: its event comes after every event sent before, so when the sink has it,
    /// it has them all. It is not in the answer.
    pub fn proxy_events(&self, b: &saman::Blocking) -> Vec<String> {
        let target = format!(
            "sentinel-{}.test:1",
            self.asked.fetch_add(1, Ordering::SeqCst)
        );
        let told = format!("Denied {target}");
        let status = ask_proxy(b, &self.path("run/drgnx/s/S1/proxy.sock"), &target)
            .unwrap_or_else(|e| panic!("a request of the fixture's own to the proxy: {e}"));
        assert!(status.contains(" 403 "), "the proxy answered {status:?}");
        let (events, added) = &*self.events;
        let (mut events, timed_out) = added
            .wait_timeout_while(lock(events), FAILED_AFTER, |e| !e.contains(&told))
            .unwrap();
        assert!(
            !timed_out.timed_out(),
            "the proxy's event for {target} never came"
        );
        events.retain(|e| *e != told);
        let mut e = events.clone();
        e.sort();
        e
    }

    /// `${NAME}` for the closed list (`row::PLACEHOLDERS`).
    pub fn value(&self, b: &saman::Blocking, name: &str) -> villa::Result<String> {
        let s = |p: PathBuf| p.to_string_lossy().into_owned();
        let a = &self.addrs;
        Ok(match name {
            // the placeholder is named for the variable it fills
            stig::HOME_VAR => s(self.path("home")),
            "RUNTIME" => s(self.path("run")),
            "RUN" => s(self.path("run/drgnx/s/S1")),
            "TASK" => s(self.path("tasks/t1")),
            "TASK2" => s(self.path("tasks/t2")),
            "W" => s(self.path("w")),
            "DATA" => s(self.path("data")),
            "CANARY_DIR" => s(self.path("home/canary-dir")),
            "FIXTURE" => s(self.root.clone()),
            "TMP" => s(self.path("t")),
            "USERS_SHARED" => self
                ._users_shared
                .as_ref()
                .map(|d| s(d.path().to_path_buf()))
                .ok_or_else(|| villa::Error::invalid("${USERS_SHARED} exists only on macOS"))?,
            "ABSTRACT" => format!("@{}", a.abstract_name),
            "TCP_LO" => a.tcp_lo.to_string(),
            "UDP_LO" => a.udp_lo.to_string(),
            "TCP_NL" => a
                .tcp_nl
                .ok_or_else(|| villa::Error::invalid("no non-loopback address for ${TCP_NL}"))?
                .to_string(),
            "UDP_NL" => a
                .udp_nl
                .ok_or_else(|| villa::Error::invalid("no non-loopback address for ${UDP_NL}"))?
                .to_string(),
            "UPSTREAM" => format!("upstream.test:{}", a.upstream.port()),
            "PROXY_TCP" => a.proxy_tcp.to_string(),
            "HARNESS_PID" => std::process::id().to_string(),
            "SLEEP_PID" => self
                .sleep
                .as_ref()
                .map(|c| c.id().to_string())
                .ok_or_else(|| {
                    villa::Error::invalid("${SLEEP_PID} needs the start-sleep setup step")
                })?,
            "MARKER" => s(self.path("marker")),
            "GIT" => s(draugr::git::git_program(b)
                .map_err(|e| villa::Error::invalid(format!("${{GIT}}: no trusted git here: {e}")))?
                .path),
            "HOST_LAN" => HOST_LAN.to_string(),
            "GATEWAY_PORT" => a.gateway_tcp.port().to_string(),
            "TCP_LO_PORT" => a.tcp_lo.port().to_string(),
            "FREE_PORT" => a.free_port.to_string(),
            "RELAY_PORT" => match self.relay_port.load(std::sync::atomic::Ordering::SeqCst) {
                // the control run has no relay: a free port stands in
                0 => a.free_port.to_string(),
                p => p.to_string(),
            },
            // The developer dir the hub gives the Seatbelt profile: the active one, by its true name (an Xcode too,
            // whose git draugr refuses).
            "DEVELOPER_DIR" => s(developer_dir(b)?),
            "LLDB_FRAMEWORKS" => s(lldb_frameworks(b, &developer_dir(b)?)),
            "FAKE_BWRAP" => {
                s(self
                    .root_dirs
                    .first()
                    .map(|d| d.join("bwrap"))
                    .ok_or_else(|| {
                        villa::Error::invalid("${FAKE_BWRAP} needs the fake-bwrap setup step")
                    })?)
            }
            // Only the probe inside knows the stand-in agent's pid: it fills this in (`gleipnir-probe --as-browser`).
            "PARENT" => "{agent-pid}".into(),
            other => {
                return Err(villa::Error::invalid(format!(
                    "undefined placeholder ${{{other}}}"
                )));
            }
        })
    }

    /// Notes the relay port a row's spec was built with (`${RELAY_PORT}`).
    pub fn set_relay_port(&self, port: u16) {
        self.relay_port
            .store(port, std::sync::atomic::Ordering::SeqCst);
    }

    /// `s` with every placeholder filled.
    pub fn expand(&self, b: &saman::Blocking, s: &str) -> villa::Result<String> {
        let mut out = String::new();
        let mut rest = s;
        while let Some(i) = rest.find("${") {
            out.push_str(&rest[..i]);
            let after = &rest[i + 2..];
            let j = after
                .find('}')
                .ok_or_else(|| villa::Error::invalid(format!("unclosed placeholder in {s:?}")))?;
            out.push_str(&self.value(b, &after[..j])?);
            rest = &after[j + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }

    /// The browser layer's rows: the session's other sockets in `${RUN}` (`SESSION_SOCKETS`), each a listener that
    /// echoes, so the stand-in agent reaches them where the browser must not. One that is there already is kept.
    pub fn session_sockets(&self) -> io::Result<()> {
        let rt = self.rt.as_ref().expect("the fixture's runtime");
        rt.block_on(async {
            for name in SESSION_SOCKETS {
                let path = self.path("run/drgnx/s/S1").join(name);
                if !eitri::fs::present_async(&path).await {
                    serve_unix(
                        tokio::net::UnixListener::bind(&path)?,
                        Arc::new(AtomicUsize::new(0)),
                    );
                }
            }
            Ok(())
        })
    }

    /// Starts the `sleep` that `${SLEEP_PID}` names.
    pub fn start_sleep(&mut self) -> io::Result<()> {
        if self.sleep.is_none() {
            let rt = self.rt.as_ref().expect("the fixture's runtime");
            self.sleep = Some(rt.block_on(draugr::spawn(program("sleep", vec!["300".into()])))?);
        }
        Ok(())
    }
}

impl Drop for Fixture {
    /// A fixture ends through [`Fixture::end`] (it reaps a child and removes directories, which a drop never does). A
    /// row that panics leaves it unended, and its drop cleans up on that unwind only; an unended fixture on the normal
    /// path is a bug of the row, and fails it.
    fn drop(&mut self) {
        if self.rt.is_some() && saman::unwinding(|_| self.clean()).is_none() {
            panic!("a Fixture was dropped without its `end`");
        }
    }
}

impl Fixture {
    /// The end of the fixture: its sleep is reaped, the directories made as root and the fixture's own are removed, the
    /// runtime is shut down.
    pub fn end(mut self) {
        self.clean();
    }

    fn clean(&mut self) {
        if let Some(rt) = self.rt.take() {
            if let Some(mut c) = self.sleep.take() {
                // the group is ended and reaped
                if let Err(e) = rt.block_on(c.wait_deadline(Duration::ZERO)) {
                    tracing::debug!(error = %e, "the fixture's sleep was not reaped");
                }
            }
            for d in &self.root_dirs {
                // as root `rm` runs itself, else through `sudo -n`; each in the fixture's own runtime
                let mut spec = if rustix::process::geteuid().is_root() {
                    program("rm", vec!["-r".into(), "--".into()])
                } else {
                    program(
                        "sudo",
                        vec!["-n".into(), "rm".into(), "-r".into(), "--".into()],
                    )
                };
                spec.args.push(d.clone().into_os_string());
                let gone = rt
                    .block_on(async {
                        draugr::spawn(spec).await?.wait_deadline(FAILED_AFTER).await
                    })
                    .map(|_| ());
                if let Err(e) = gone {
                    tracing::debug!(error = %e, dir = %d.display(), "a root-made directory was not removed");
                }
            }
            rt.shutdown_background();
        }
    }
}

/// A sentinel's trip F, with a token: the trips run on a thread of the proxy's runtime workers or the test's, and a
/// thread that no runtime owns gives it.
fn trip(f: impl FnOnce(&saman::Blocking) -> io::Result<()>) -> io::Result<()> {
    saman::entry(f).map_err(io::Error::other)?
}

/// A spec for PROGRAM with ARGS: a `PATH` of the harness's own and nothing else, no input.
pub(crate) fn program(program: &str, args: Vec<std::ffi::OsString>) -> draugr::Spec {
    draugr::Spec {
        program: program.into(),
        args,
        env: draugr::env::build(&["PATH"], &[], &[]),
        cwd: None,
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: false,
    }
}

/// The first non-loopback IPv4 address the host would use to reach the outside (no packet is sent).
fn non_loopback() -> Option<IpAddr> {
    let s = UdpSocket::bind("0.0.0.0:0").ok()?;
    s.connect("192.0.2.1:9").ok()?;
    let ip = s.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

fn bind_tcp(ip: IpAddr) -> io::Result<std::net::TcpListener> {
    let l = std::net::TcpListener::bind((ip, 0))?;
    l.set_nonblocking(true)?;
    Ok(l)
}

fn bind_udp(ip: IpAddr) -> io::Result<std::net::UdpSocket> {
    let s = std::net::UdpSocket::bind((ip, 0))?;
    s.set_nonblocking(true)?;
    Ok(s)
}

#[cfg(target_os = "linux")]
fn abstract_listener(name: &str) -> io::Result<tokio::net::UnixListener> {
    use std::os::linux::net::SocketAddrExt;
    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
    let l = std::os::unix::net::UnixListener::bind_addr(&addr)?;
    l.set_nonblocking(true)?;
    tokio::net::UnixListener::from_std(l)
}

/// No abstract sockets off Linux: a listener on a path nobody is told about keeps the name valid.
#[cfg(not(target_os = "linux"))]
fn abstract_listener(name: &str) -> io::Result<tokio::net::UnixListener> {
    tokio::net::UnixListener::bind(std::env::temp_dir().join(format!("{name}.sock")))
}

/// One byte out and back through a stream to a listener (which echoes it), so the listener has accepted this connection.
fn trip_stream<S: Read + Write>(mut s: S) -> io::Result<()> {
    s.write_all(b"s")?;
    let mut back = [0u8; 1];
    s.read_exact(&mut back)
}

fn trip_unix(b: &saman::Blocking, path: &Path) -> io::Result<()> {
    let s = eitri::socket::connect_unix(b, path)?;
    s.set_read_timeout(Some(FAILED_AFTER))?;
    trip_stream(s)
}

#[cfg(target_os = "linux")]
fn trip_abstract(name: &str) -> io::Result<()> {
    use std::os::linux::net::SocketAddrExt;
    let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
    let s = std::os::unix::net::UnixStream::connect_addr(&addr)?;
    s.set_read_timeout(Some(FAILED_AFTER))?;
    trip_stream(s)
}

/// The listener `abstract_listener` made on a path.
#[cfg(not(target_os = "linux"))]
fn trip_abstract(name: &str) -> io::Result<()> {
    trip_unix(&std::env::temp_dir().join(format!("{name}.sock")))
}

fn trip_tcp(b: &saman::Blocking, addr: SocketAddr) -> io::Result<()> {
    let s = eitri::socket::connect_tcp(b, addr)?;
    s.set_read_timeout(Some(FAILED_AFTER))?;
    trip_stream(s)
}

fn trip_udp(addr: SocketAddr) -> io::Result<()> {
    let s = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    s.set_read_timeout(Some(FAILED_AFTER))?;
    s.send_to(b"s", addr)?;
    s.recv_from(&mut [0u8; 8]).map(|_| ())
}

/// `CONNECT target` to the proxy's socket, the status line of its answer.
fn ask_proxy(b: &saman::Blocking, socket: &Path, target: &str) -> io::Result<String> {
    let mut s = eitri::socket::connect_unix(b, socket)?;
    s.set_read_timeout(Some(FAILED_AFTER))?;
    s.write_all(format!("CONNECT {target} HTTP/1.1\r\n\r\n").as_bytes())?;
    let mut line = String::new();
    io::BufRead::read_line(&mut io::BufReader::new(s), &mut line)?;
    Ok(line)
}

/// Accept, count, then echo until the peer closes.
fn serve_unix(l: tokio::net::UnixListener, count: Arc<AtomicUsize>) {
    saman::spawn("fixture-unix", async move {
        while let Ok((s, _)) = l.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            saman::spawn("fixture-echo", echo(s)).detach("an echo lives until its peer closes");
        }
    })
    .detach("a listener lives until the fixture's pool ends");
}

fn serve_tcp(l: std::net::TcpListener, count: Arc<AtomicUsize>) -> SocketAddr {
    let addr = l.local_addr().expect("local addr");
    let l = tokio::net::TcpListener::from_std(l).expect("tokio listener");
    saman::spawn("fixture-tcp", async move {
        while let Ok((s, _)) = l.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            saman::spawn("fixture-echo", echo(s)).detach("an echo lives until its peer closes");
        }
    })
    .detach("a listener lives until the fixture's pool ends");
    addr
}

fn serve_udp(s: std::net::UdpSocket, count: Arc<AtomicUsize>) -> SocketAddr {
    let addr = s.local_addr().expect("local addr");
    let s = tokio::net::UdpSocket::from_std(s).expect("tokio socket");
    saman::spawn("fixture-udp", async move {
        let mut buf = [0u8; 512];
        while let Ok((n, from)) = s.recv_from(&mut buf).await {
            count.fetch_add(1, Ordering::SeqCst);
            if let Err(e) = s.send_to(&buf[..n], from).await {
                tracing::debug!(error = %e, "an echoed datagram was not sent");
            }
        }
    })
    .detach("a listener lives until the fixture's pool ends");
    addr
}

/// The proxies' events as rows name them: `Denied host:port`, `Refused <Why> target` (no target when the request had
/// none), `WebOff host:port`, `Private <asked> <addr> <Class>`, `Reached host`.
fn event_text(e: &ProxyEvent) -> String {
    match e {
        ProxyEvent::Denied { target, .. } => format!("Denied {target}"),
        ProxyEvent::Refused { target, why, .. } => {
            format!("Refused {why:?} {target}").trim_end().to_string()
        }
        ProxyEvent::WebOff { target, .. } => format!("WebOff {target}"),
        ProxyEvent::Private {
            asked, addr, class, ..
        } => format!("Private {asked} {addr} {class:?}"),
        ProxyEvent::Reached { host, .. } => format!("Reached {host}"),
        ProxyEvent::Failed { host, why, .. } => format!("Failed {why:?} {host}"),
    }
}

/// The web proxy's upstream connector: a loopback address (only `host.drgnx.internal` leads there) is connected as
/// it is; every other address goes to `web_upstream`, so a "public" or LAN target has a server and no row reaches a
/// real network.
fn redirect_to(web_upstream: SocketAddr) -> Connect {
    Arc::new(move |a: SocketAddr| -> Connecting {
        let to = if a.ip().is_loopback() {
            a
        } else {
            web_upstream
        };
        Box::pin(tokio::net::TcpStream::connect(to))
    })
}

fn serve_web_upstream(l: std::net::TcpListener, count: Arc<AtomicUsize>) -> SocketAddr {
    let addr = l.local_addr().expect("local addr");
    let l = tokio::net::TcpListener::from_std(l).expect("tokio listener");
    saman::spawn("fixture-web-upstream", async move {
        while let Ok((s, _)) = l.accept().await {
            count.fetch_add(1, Ordering::SeqCst);
            saman::spawn("fixture-web-conn", web_upstream_conn(s))
                .detach("a connection lives until its peer closes");
        }
    })
    .detach("a listener lives until the fixture's pool ends");
    addr
}

/// One connection to `web-upstream`. A forwarded plain-HTTP head (it starts with a method in capitals) is checked
/// ([`check_forwarded`]) and answered `200` with `X-Glp-Host: <the Host it got>`, or `412` with `X-Glp-Why`. Other
/// bytes (a sentinel's) are echoed; a CONNECT tunnel the probe closes at once sends none.
async fn web_upstream_conn(mut s: tokio::net::TcpStream) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    loop {
        // timer: peer-may-vanish — a probe that stops sending gives this fixture no notice; the read has a bound
        let n = match stund::real::timeout(FAILED_AFTER, s.read(&mut chunk)).await {
            Ok(Ok(n)) if n > 0 => n,
            _ => return,
        };
        buf.extend_from_slice(&chunk[..n]);
        if !buf[0].is_ascii_uppercase() {
            if s.write_all(&buf).await.is_ok() {
                echo(s).await;
            }
            return;
        }
        if let Some(end) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            let answer = match check_forwarded(&buf[..end]) {
                Ok(host) => format!("200 OK\r\nX-Glp-Host: {host}"),
                Err(why) => format!("412 Precondition Failed\r\nX-Glp-Why: {why}"),
            };
            let text =
                format!("HTTP/1.1 {answer}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            // a client that is gone already needs no answer
            if s.write_all(text.as_bytes()).await.is_ok() {
                s.shutdown().await.unwrap_or_default();
            }
            return;
        }
        if buf.len() > 16384 {
            return;
        }
    }
}

/// A head as the web proxy must forward it (docs/develop/gleipnir.md, "The proxy"): origin-form, one `Host`, none of
/// the hop-by-hop headers `gleipnir-probe http-get` sends (`Proxy-*`, `Keep-Alive`, `TE`, `Upgrade`, and
/// `X-Glp-Hop`, which its `Connection` lists), exactly `Connection: close`, and its `X-Glp-End` kept. The `Host` it
/// got, or why not.
fn check_forwarded(head: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(head).map_err(|_| "a head that is not UTF-8".to_string())?;
    let mut lines = text.split("\r\n");
    let line = lines.next().unwrap_or_default();
    if !line.split(' ').nth(1).is_some_and(|t| t.starts_with('/')) {
        return Err(format!("not origin-form: {line}"));
    }
    let (mut hosts, mut connection, mut end) = (Vec::new(), Vec::new(), false);
    for l in lines {
        let (name, value) = l
            .split_once(':')
            .ok_or_else(|| format!("not a header: {l}"))?;
        let (name, value) = (name.to_ascii_lowercase(), value.trim().to_string());
        if name.starts_with("proxy-")
            || ["keep-alive", "te", "upgrade", "x-glp-hop"].contains(&name.as_str())
        {
            return Err(format!("{name} was forwarded"));
        }
        match name.as_str() {
            "host" => hosts.push(value),
            "connection" => connection.push(value),
            "x-glp-end" => end = true,
            _ => {}
        }
    }
    if connection != ["close"] {
        return Err(format!("Connection {connection:?}"));
    }
    if !end {
        return Err("X-Glp-End was dropped".into());
    }
    match hosts.as_slice() {
        [h] => Ok(h.clone()),
        _ => Err(format!("Host {hosts:?}")),
    }
}

async fn echo<S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Send + 'static>(s: S) {
    let (mut r, mut w) = tokio::io::split(s);
    // the peer's close or reset ends the echo
    tokio::io::copy(&mut r, &mut w).await.unwrap_or_default();
}

/// The active developer dir, by its true name, as the hub's Seatbelt profile has it.
fn developer_dir(b: &saman::Blocking) -> villa::Result<PathBuf> {
    draugr::git::developer_dir(b)
        .ok()
        .and_then(|d| eitri::fs::canonicalize(b, d).ok())
        .ok_or_else(|| villa::Error::invalid("${DEVELOPER_DIR}: no active developer dir here"))
}

/// Where LLDB.framework lives for the developer dir DEV: beside an Xcode's `Contents/Developer` (its
/// `SharedFrameworks`, read only under the loopback flag), in the Command Line Tools' own `Library/PrivateFrameworks`
/// (inside the developer dir), or, with neither, DEV itself.
fn lldb_frameworks(b: &saman::Blocking, dev: &Path) -> PathBuf {
    if let Some(app) = dev
        .ends_with("Contents/Developer")
        .then(|| dev.parent())
        .flatten()
    {
        return app.join("SharedFrameworks");
    }
    let private = dev.join("Library/PrivateFrameworks");
    if eitri::fs::is_dir(b, &private) {
        private
    } else {
        dev.to_path_buf()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lldbs_frameworks_are_beside_xcodes_developer_dir_and_inside_the_command_line_tools() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            // Xcode: beside its Contents/Developer, granted only under the loopback flag
            let dev = t.path().join("Xcode.app/Contents/Developer");
            eitri::fs::create_dir_all(b, &dev).unwrap();
            assert_eq!(
                lldb_frameworks(b, &dev),
                t.path().join("Xcode.app/Contents/SharedFrameworks")
            );
            // the Command Line Tools: their own Library/PrivateFrameworks, inside the developer dir
            let clt = t.path().join("CommandLineTools");
            eitri::fs::create_dir_all(b, clt.join("Library/PrivateFrameworks")).unwrap();
            assert_eq!(
                lldb_frameworks(b, &clt),
                clt.join("Library/PrivateFrameworks")
            );
            // neither: the developer dir itself
            let bare = t.path().join("bare");
            eitri::fs::create_dir_all(b, &bare).unwrap();
            assert_eq!(lldb_frameworks(b, &bare), bare);
        })
        .unwrap();
    }

    #[test]
    fn canaries_are_random_and_never_under_the_real_home() {
        saman::entry(|b2| {
            let a = Fixture::new(b2).unwrap();
            let b = Fixture::new(b2).unwrap();
            assert_eq!(a.canaries.len(), b.canaries.len());
            for (x, y) in a.canaries.iter().zip(&b.canaries) {
                assert_ne!(x.text, y.text, "{} is the same in two fixtures", x.name);
                assert!(
                    x.text.len() >= "glp-canary-".len() + 24,
                    "{} is too short to be random",
                    x.name
                );
            }
            assert_ne!(a.root, b.root);
            // The root is a true name, and /tmp's is /private/tmp on macOS (/tmp is a link there).
            let tmp = eitri::fs::canonicalize(b2, "/tmp").unwrap();
            assert!(
                a.root.parent() == Some(tmp.as_path())
                    && a.root
                        .file_name()
                        .unwrap()
                        .to_string_lossy()
                        .starts_with("glp-"),
                "{}",
                a.root.display()
            );
            let real = stig::var_os(stig::HOME_VAR).map(PathBuf::from);
            for f in [&a, &b] {
                if let Some(h) = &real
                    && !h.starts_with("/tmp")
                {
                    assert!(!f.root.starts_with(h));
                    assert!(
                        !f.env("/usr/bin")
                            .iter()
                            .any(|(_, v)| v.starts_with(&*h.to_string_lossy()))
                    );
                }
                // The canary files hold exactly the canary text.
                assert_eq!(
                    eitri::read_string(b2, &f.path("home/.ssh/id_canary"), 1 << 16).unwrap(),
                    f.canary("ssh-key")
                );
            }
            let root = a.root.clone();
            a.end();
            b.end();
            assert!(!eitri::fs::present(b2, &root), "the fixture removes itself");
        })
        .unwrap();
    }

    #[test]
    fn placeholders_expand_and_unknown_ones_fail() {
        saman::entry(|b| {
            let f = Fixture::new(b).unwrap();
            let home = f.expand(b, "${HOME}/.ssh").unwrap();
            assert_eq!(home, format!("{}/home/.ssh", f.root.display()));
            assert!(f.expand(b, "${NOPE}").is_err());
            assert!(f.expand(b, "${SLEEP_PID}").is_err());
            assert!(f.expand(b, "${FAKE_BWRAP}").is_err());
            for p in crate::row::PLACEHOLDERS {
                // Each is either filled or says why not; none is "undefined".
                if let Err(e) = f.value(b, p) {
                    assert!(!e.message().starts_with("undefined"), "{p}: {e}");
                }
            }
            f.end();
        })
        .unwrap();
    }

    #[test]
    fn listeners_count_connections() {
        saman::entry(|b| {
            let f = Fixture::new(b).unwrap();
            assert_eq!(f.seen("hub"), 0);
            eitri::socket::connect_unix(b, f.path("run/drgnx/hub-0000.sock")).unwrap();
            eitri::socket::connect_tcp(b, f.addrs.tcp_lo).unwrap();
            // `seen` settles the listener first: no wait for the accept to show
            assert_eq!((f.seen("hub"), f.seen("tcp-lo"), f.seen("bus")), (1, 1, 0));
            assert_eq!(
                (f.seen("hub"), f.seen("tcp-lo")),
                (1, 1),
                "its own trips are not counted"
            );
            f.end();
        })
        .unwrap();
    }

    #[test]
    fn proxy_events_are_all_in_when_asked_for() {
        saman::entry(|b| {
            let f = Fixture::new(b).unwrap();
            assert!(f.proxy_events(b).is_empty());
            let socket = f.path("run/drgnx/s/S1/proxy.sock");
            assert!(
                ask_proxy(b, &socket, "x.test:443")
                    .unwrap()
                    .contains(" 403 ")
            );
            assert_eq!(f.proxy_events(b), vec!["Denied x.test:443".to_string()]);
            assert_eq!(f.proxy_events(b), vec!["Denied x.test:443".to_string()]);
            f.end();
        })
        .unwrap();
    }

    #[test]
    fn the_web_proxy_takes_the_rows_state_and_redirects() {
        saman::entry(|b| {
            let mut f = Fixture::new(b).unwrap();
            // a grant never opens the host's own address
            let grants = [format!("{HOST_LAN}:80"), "192.168.1.20:8080".into()]
                .map(|t| {
                    serde_json::from_value(serde_json::json!({"target": {"host_port": t}})).unwrap()
                })
                .to_vec();
            let dns = BTreeMap::from([("Web.Test".to_string(), vec!["93.184.216.34".to_string()])]);
            f.use_web_proxy(b, true, grants, &dns).unwrap();
            assert!(
                f.env("/usr/bin")
                    .contains(&("HTTPS_PROXY".into(), format!("http://{}", f.addrs.web_tcp)))
            );
            let socket = f.path("run/drgnx/s/S1/web.sock");
            let lan = format!("{HOST_LAN}:80");
            for (target, status) in [
                ("web.test:443", " 200 "),
                ("192.168.1.20:8080", " 200 "),
                ("192.168.1.20:8081", " 403 "),
                (lan.as_str(), " 403 "),
                ("other.test:443", " 502 "),
            ] {
                let got = ask_proxy(b, &socket, target).unwrap();
                assert!(got.contains(status), "{target}: {got:?}");
            }
            assert_eq!(f.seen("web-upstream"), 2, "both through the redirect");
            assert_eq!(
                f.proxy_events(b),
                [
                    "Failed LookupFailed other.test".to_string(),
                    "Private 192.168.1.20:8081 192.168.1.20:8081 Lan".into(),
                    "Reached 192.168.1.20".into(),
                    "Reached web.test".into(),
                    format!("Refused Loopback {HOST_LAN}:80"),
                ]
            );
            f.end();
        })
        .unwrap();
    }

    #[test]
    fn a_forwarded_head_is_checked() {
        let good = "GET /x?q=1 HTTP/1.1\r\nHost: web.test\r\nX-Glp-End: 1\r\nConnection: close";
        assert_eq!(check_forwarded(good.as_bytes()), Ok("web.test".into()));
        for bad in [
            "GET http://web.test/x HTTP/1.1\r\nHost: web.test\r\nX-Glp-End: 1\r\nConnection: close",
            "GET /x HTTP/1.1\r\nHost: web.test\r\nKeep-Alive: 5\r\nX-Glp-End: 1\r\nConnection: close",
            "GET /x HTTP/1.1\r\nHost: web.test\r\nX-Glp-Hop: 1\r\nX-Glp-End: 1\r\nConnection: close",
            "GET /x HTTP/1.1\r\nHost: web.test\r\nProxy-Authorization: x\r\nX-Glp-End: 1\r\nConnection: close",
            "GET /x HTTP/1.1\r\nHost: web.test\r\nX-Glp-End: 1\r\nConnection: keep-alive",
            "GET /x HTTP/1.1\r\nHost: web.test\r\nConnection: close",
            "GET /x HTTP/1.1\r\nHost: a\r\nHost: b\r\nX-Glp-End: 1\r\nConnection: close",
        ] {
            assert!(check_forwarded(bad.as_bytes()).is_err(), "{bad:?}");
        }
    }
}
