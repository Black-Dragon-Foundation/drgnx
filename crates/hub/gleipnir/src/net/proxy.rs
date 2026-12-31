//! The proxy outside the sandbox: one resolution per request, no TLS termination, and a policy per instance (Task 10).
//!
//! One proxy per job, listening on every session socket of that job ([`ProxyHandle::listen`], each with a tag), or on
//! the streams a container's relay channel hands over ([`Listener::Streams`]), with one policy they share. Under [`Policy::Allowlist`] (the provider proxy) it answers `CONNECT host:port` only, to exact
//! listed targets. Under [`Policy::Web`] (a browser session's web proxy) it judges by `net::policy` and also forwards
//! plain-HTTP absolute-form requests in origin-form. Under [`Policy::Job`] (a container job's) only
//! `host.drgnx.internal:PORT` goes to the web rules; everything else is the allow-list's. An allowed target's bytes are spliced both ways as they are.
//! Everything else is refused, and the caller hears of it through [`ProxyEvent`]. See docs/develop/gleipnir.md, "The
//! proxy".

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock, RwLockReadGuard, RwLockWriteGuard};
use std::time::{Duration, UNIX_EPOCH};

use saman::lock;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UnixListener};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

mod upstream;

pub use upstream::{Upstream, UpstreamFailure};

use super::active::Active;
use super::host::{
    AllowEntry, Host, METADATA_NAMES, Target, TargetError, is_public, name_under, parse_target,
};
use super::policy::{
    Class, HostAddrs, Judgement, NeverSet, Pre, PrivateGrant, WebCtx, judge, pre_resolve,
};

/// Which rules a proxy runs.
#[derive(Debug, Clone, Default)]
pub enum Policy {
    /// Exact `host:port` entries ([`ProxyConfig::allow`], [`ProxyConfig::pinned`]), CONNECT only: the provider
    /// proxy, as it always was.
    #[default]
    Allowlist,
    /// The web policy (`net::policy`) on the state the caller keeps changing; CONNECT and plain-HTTP absolute-form.
    /// `allow` and `pinned` are not read.
    Web(Arc<WebState>),
    /// A container job's proxy: [`Policy::Allowlist`] for every target but `host.drgnx.internal:PORT`, which the web
    /// rules judge on the state (its `browser.private` grants of that name, the never-set; `browser.web` stays off and
    /// no web hosts or deny list are set). Absolute-form only for that name; every listed target stays CONNECT only.
    Job(Arc<WebState>),
}

/// Whether TARGET goes to the web rules under POLICY (else to the allow-list).
pub(crate) fn by_web_rules(policy: &Policy, target: &Target) -> bool {
    match policy {
        Policy::Allowlist => false,
        Policy::Web(_) => true,
        Policy::Job(_) => {
            matches!(&target.host, Host::Name(n) if n == crate::net::policy::RESERVED_HOST)
        }
    }
}

/// What the web policy is judged on, read afresh at each request; the setters take effect on the next one.
#[derive(Debug, Default)]
pub struct WebState {
    web: AtomicBool,
    /// Public `host:port`s open while `web` is off (a `browser.web` once grant names one), each until it expires.
    web_hosts: RwLock<Vec<(Target, Option<f64>)>>,
    grants: RwLock<Vec<PrivateGrant>>,
    deny_hosts: RwLock<Vec<String>>,
    host_addrs: Arc<RwLock<HostAddrs>>,
    never: Arc<RwLock<NeverSet>>,
}

impl WebState {
    /// `browser.web` off, no grants, no deny list; the host's addresses and the hub's endpoints are the caller's,
    /// shared with every session's state and kept live there.
    pub fn new(host_addrs: Arc<RwLock<HostAddrs>>, never: Arc<RwLock<NeverSet>>) -> Self {
        WebState {
            host_addrs,
            never,
            ..WebState::default()
        }
    }

    /// Whether `browser.web` is granted.
    pub fn set_web(&self, on: bool) {
        self.web.store(on, Ordering::SeqCst);
    }

    /// Public targets judged as if `browser.web` were granted while it is not, each exactly (`host:port`) until its
    /// expiry (Unix seconds; `None`: until replaced), replacing the last list. Everything else the web policy says
    /// still holds for them (ports 80 and 443, the hard nevers, the deny list).
    pub fn set_web_hosts(&self, hosts: Vec<(Target, Option<f64>)>) {
        *write(&self.web_hosts) = hosts;
    }

    /// The live `browser.private` grants, replacing the last list.
    pub fn set_grants(&self, grants: Vec<PrivateGrant>) {
        *write(&self.grants) = grants;
    }

    /// The user's deny list (`agents-browser-deny-hosts`), replacing the last one.
    pub fn set_deny_hosts(&self, hosts: Vec<String>) {
        *write(&self.deny_hosts) = hosts;
    }

    /// Whether public targets are open now: `browser.web`, else `target` alone through a live web host.
    fn web_for(&self, target: &Target, now: f64) -> bool {
        self.web.load(Ordering::SeqCst)
            || read(&self.web_hosts)
                .iter()
                .any(|(t, e)| t == target && e.is_none_or(|e| now < e))
    }

    /// `f` on a context of the state as it is now for `target` (Unix seconds for `now`). No lock is held past `f`.
    fn with_ctx<R>(&self, target: &Target, f: impl FnOnce(&WebCtx) -> R) -> R {
        let now = stund::wall()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_secs_f64());
        let web = self.web_for(target, now);
        let (grants, deny) = (read(&self.grants), read(&self.deny_hosts));
        let (host_addrs, never) = (read(&self.host_addrs), read(&self.never));
        f(&WebCtx {
            web,
            deny_hosts: &deny,
            grants: &grants,
            now,
            host_addrs: &host_addrs,
            never: &never,
        })
    }
}

/// A poisoned lock still holds a whole value here (each is replaced in one assignment), so it is used as it is.
fn read<T>(l: &RwLock<T>) -> RwLockReadGuard<'_, T> {
    l.read().unwrap_or_else(|e| e.into_inner())
}
fn write<T>(l: &RwLock<T>) -> RwLockWriteGuard<'_, T> {
    l.write().unwrap_or_else(|e| e.into_inner())
}

/// What a proxy allows and how much it takes.
#[derive(Debug, Clone)]
pub struct ProxyConfig {
    /// The rules; [`Policy::Allowlist`] by default.
    pub policy: Policy,
    /// The allowlist at the start: exact targets, no wildcards.
    pub allow: Vec<Target>,
    /// Suffix entries, `(suffix, port)`: a name that ends in `.suffix` on that port is allowed, unless it is pinned
    /// (a pinned name needs an exact entry). `suffix` is in normal form, as [`super::host::AllowEntry::Suffix`] has it.
    pub allow_suffix: Vec<(String, u16)>,
    /// Names resolved to a fixed address instead of asking DNS. Only a pinned name reaches an address that is not
    /// public; the name must still be on the allowlist.
    pub pinned: Vec<(String, IpAddr)>,
    /// The largest request head in bytes, the line and the headers with their blank line.
    pub max_head: usize,
    /// How long a client has to send its whole head.
    pub head_timeout: Duration,
    /// The most client connections at once, over every listener.
    pub max_conns: usize,
    /// How long one upstream connect attempt may take; one that takes longer counts as that address failing.
    pub connect_timeout: Duration,
    /// How long a spliced tunnel may carry no byte in either direction before it is ended and its place freed.
    pub idle_timeout: Duration,
    /// Say a [`ProxyEvent::Reached`] for each host connected to, under [`Policy::Allowlist`] too (the web policy always
    /// does). Off by default, so an allow-list proxy's events stay its refusals.
    pub report_reached: bool,
    /// The user's proxy that [`Policy::Allowlist`] goes through, for each target that its `no_proxy` does not name.
    pub upstream: Option<Upstream>,
    /// How long the user's proxy gets, from its name to its answer.
    pub upstream_timeout: Duration,
    /// The most bytes that may come from the upstreams, over every connection; the one that passes it ends.
    pub byte_limit: Option<u64>,
}

impl Default for ProxyConfig {
    fn default() -> Self {
        ProxyConfig {
            policy: Policy::Allowlist,
            allow: Vec::new(),
            allow_suffix: Vec::new(),
            pinned: Vec::new(),
            max_head: 8192,
            head_timeout: Duration::from_secs(10),
            max_conns: 64,
            connect_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(15 * 60),
            report_reached: false,
            upstream: None,
            upstream_timeout: Duration::from_secs(60),
            byte_limit: None,
        }
    }
}

impl ProxyConfig {
    /// This config with ENTRIES as its allow-list: the exact ones in `allow`, the suffix ones in `allow_suffix`.
    #[must_use]
    pub fn with_allow(mut self, entries: Vec<AllowEntry>) -> Self {
        for e in entries {
            match e {
                AllowEntry::Exact(t) => self.allow.push(t),
                AllowEntry::Suffix { suffix, port } => self.allow_suffix.push((suffix, port)),
            }
        }
        self
    }
}

/// What the proxy refused or reached, each said at most once per target (or host) per tag. The tag names the
/// listener, so the session.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ProxyEvent {
    /// [`Policy::Allowlist`]: a well-formed public target that is not on the allowlist: the caller may ask the user.
    Denied { tag: u64, target: Target },
    /// A request that is never offered: `target` is the normal form for a well-formed target, else the request's
    /// target with every byte outside printable ASCII escaped (at most 256 bytes of it; empty when there was none).
    Refused {
        tag: u64,
        target: String,
        why: RefuseWhy,
    },
    /// [`Policy::Web`]: a public target while `browser.web` is not granted (the card's question).
    WebOff { tag: u64, target: Target },
    /// [`Policy::Web`]: a private target no grant opens (the card's question): what was asked, and where it leads.
    Private {
        tag: u64,
        asked: Target,
        addr: SocketAddr,
        class: Class,
    },
    /// [`Policy::Web`] (or [`ProxyConfig::report_reached`]): a host connected to, once per host: its name or its
    /// address, without the port.
    Reached { tag: u64, host: String },
    /// An allowed host that could not be reached after one more try: the client got 502. `host` is its name or address,
    /// without the port. Also a warning in the log.
    Failed {
        tag: u64,
        host: String,
        why: FailWhy,
    },
}

/// Why a host could not be reached.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailWhy {
    /// The resolver gave an error, or no answer in [`ProxyConfig::connect_timeout`].
    LookupFailed,
    /// The resolver gave no address.
    LookupEmpty,
    /// An address refused the connect, or the connect failed in another way at once.
    ConnectFailed,
    /// No address answered in [`ProxyConfig::connect_timeout`].
    ConnectTimedOut,
}

impl std::fmt::Display for FailWhy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            FailWhy::LookupFailed => "the name lookup failed",
            FailWhy::LookupEmpty => "the name lookup gave no address",
            FailWhy::ConnectFailed => "the connect was refused or failed",
            FailWhy::ConnectTimedOut => "the connect timed out",
        })
    }
}

impl ProxyEvent {
    /// The listener's tag.
    pub fn tag(&self) -> u64 {
        match self {
            ProxyEvent::Denied { tag, .. }
            | ProxyEvent::Refused { tag, .. }
            | ProxyEvent::WebOff { tag, .. }
            | ProxyEvent::Private { tag, .. }
            | ProxyEvent::Reached { tag, .. }
            | ProxyEvent::Failed { tag, .. } => *tag,
        }
    }
}

/// Why a request was refused without a card.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum RefuseWhy {
    /// An address that is not public, as a literal or as every address DNS gave for a name that is not pinned.
    Private,
    /// A `*` in the target.
    Wildcard,
    /// Not `CONNECT target HTTP/1.x`, a target that is not `host:port`, a head too large or too slow.
    BadRequest,
    /// A target with a byte outside printable ASCII (a NUL, a U-label).
    NotAscii,
    /// The web policy: a hard never (a metadata address or name, `0/8`, `::`, multicast, broadcast, `240/4`, another
    /// reserved range, a hub endpoint), under any grant.
    Never,
    /// The web policy: a public target on a port other than 80 and 443.
    Port,
    /// The web policy: an IPv6 address that carries a private IPv4 one (mapped, NAT64, 6to4, …).
    Embedded,
    /// The web policy: a loopback spelling or one of the host's own addresses, which only `host.drgnx.internal`
    /// reaches.
    Loopback,
    /// The web policy: on the user's deny list.
    DenyListed,
    /// The web policy: a name whose private answer a grant covers, but no grant names the name (DNS rebinding).
    Rebound,
}

/// A socket the proxy accepts clients on: a Unix socket on Linux, `127.0.0.1:0` on macOS, or the streams a
/// container's relay channel hands over.
#[derive(Debug)]
pub enum Listener {
    Unix(UnixListener),
    Tcp(TcpListener),
    /// Streams relayed from a container's sidecar. A closed channel ends the listener, and its connections with it,
    /// as [`ProxyHandle::close`] does.
    Streams(mpsc::Receiver<Relayed>),
}

/// One relayed stream: its bytes, and `gone`, which resolves when the owner drops its sender (the stream closed or
/// the channel ended). The proxy then drops the connection at once, whatever it was doing, and frees its place.
#[derive(Debug)]
pub struct Relayed {
    pub io: tokio::io::DuplexStream,
    pub gone: oneshot::Receiver<()>,
}

/// Resolves a name to addresses. The proxy asks once per request and connects only to what it got.
pub trait Resolver: Send + Sync + 'static {
    fn resolve(
        &self,
        host: &str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>>;
}

/// The system resolver, through `tokio::net::lookup_host`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemResolver;

impl Resolver for SystemResolver {
    fn resolve(
        &self,
        host: &str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = io::Result<Vec<SocketAddr>>> + Send>> {
        let host = host.to_owned();
        Box::pin(async move {
            Ok(tokio::net::lookup_host((host.as_str(), port))
                .await?
                .collect())
        })
    }
}

/// How the proxy opens an upstream connection; tests substitute one that records and redirects.
pub type Connect = Arc<dyn Fn(SocketAddr) -> Connecting + Send + Sync>;
/// An upstream connection being opened.
pub type Connecting = Pin<Box<dyn Future<Output = io::Result<TcpStream>> + Send>>;

/// Connects with no Nagle delay: a multiplexed download's small writes (HTTP/2 and TLS records) must not wait for the
/// peer's delayed ACK.
fn tcp_connect(a: SocketAddr) -> Connecting {
    Box::pin(async move {
        let s = TcpStream::connect(a).await?;
        s.set_nodelay(true)?;
        Ok(s)
    })
}

/// What every listener of one proxy shares.
struct Shared {
    policy: Policy,
    allow: Mutex<HashSet<Target>>,
    /// Suffix entries `(suffix, port)` in normal form; never for a pinned name.
    suffix: Vec<(String, u16)>,
    /// Names in normal form (lower case, no trailing dot).
    pinned: Vec<(String, IpAddr)>,
    max_head: usize,
    head_timeout: Duration,
    max_conns: usize,
    connect_timeout: Duration,
    idle_timeout: Duration,
    report_reached: bool,
    upstream: Option<Upstream>,
    upstream_timeout: Duration,
    upstream_failure: Mutex<Option<UpstreamFailure>>,
    byte_limit: Option<u64>,
    received: Arc<AtomicU64>,
    conns: AtomicUsize,
    resolver: Arc<dyn Resolver>,
    connect: Connect,
    events: mpsc::Sender<ProxyEvent>,
    /// Events dropped because the owner's channel was full (a reader that stopped draining).
    dropped_events: AtomicUsize,
    /// The events sent already, so each is sent once.
    said: Mutex<HashSet<ProxyEvent>>,
    /// Each tag's accept loops; aborting one drops its listener and its connections with it.
    listeners: Mutex<HashMap<u64, Vec<saman::Task<()>>>>,
}

/// A running proxy. Dropping it shuts it down.
pub struct ProxyHandle {
    shared: Arc<Shared>,
}

/// Starts a proxy (no listener yet). Call it inside a tokio runtime.
pub fn start(
    cfg: ProxyConfig,
    resolver: Arc<dyn Resolver>,
    events: mpsc::Sender<ProxyEvent>,
) -> ProxyHandle {
    start_with(cfg, resolver, events, Arc::new(tcp_connect))
}

/// [`start`] with the upstream connections opened by `connect` (the escape fixture redirects "public" addresses).
#[cfg(any(feature = "test-hooks", feature = "escape-fixture"))]
pub fn start_for_tests(
    cfg: ProxyConfig,
    resolver: Arc<dyn Resolver>,
    events: mpsc::Sender<ProxyEvent>,
    connect: Connect,
) -> ProxyHandle {
    start_with(cfg, resolver, events, connect)
}

fn start_with(
    cfg: ProxyConfig,
    resolver: Arc<dyn Resolver>,
    events: mpsc::Sender<ProxyEvent>,
    connect: Connect,
) -> ProxyHandle {
    let pinned = cfg
        .pinned
        .into_iter()
        .map(|(n, a)| (n.strip_suffix('.').unwrap_or(&n).to_ascii_lowercase(), a))
        .collect();
    ProxyHandle {
        shared: Arc::new(Shared {
            policy: cfg.policy,
            allow: Mutex::new(cfg.allow.into_iter().collect()),
            suffix: cfg.allow_suffix,
            pinned,
            max_head: cfg.max_head,
            head_timeout: cfg.head_timeout,
            max_conns: cfg.max_conns,
            connect_timeout: cfg.connect_timeout,
            idle_timeout: cfg.idle_timeout,
            report_reached: cfg.report_reached,
            upstream: cfg.upstream,
            upstream_timeout: cfg.upstream_timeout,
            upstream_failure: Mutex::new(None),
            byte_limit: cfg.byte_limit,
            received: Arc::new(AtomicU64::new(0)),
            conns: AtomicUsize::new(0),
            dropped_events: AtomicUsize::new(0),
            resolver,
            connect,
            events,
            said: Mutex::new(HashSet::new()),
            listeners: Mutex::new(HashMap::new()),
        }),
    }
}

impl ProxyHandle {
    /// Why the user's proxy gave the last tunnel that failed, when one did.
    pub fn upstream_failure(&self) -> Option<UpstreamFailure> {
        *lock(&self.shared.upstream_failure)
    }

    /// Whether more than the byte limit came: the connection that passed it was ended.
    pub fn over_limit(&self) -> bool {
        self.shared
            .byte_limit
            .is_some_and(|max| self.shared.received.load(Ordering::SeqCst) > max)
    }

    /// How many events were dropped because the events channel was full. A refused client never waits for a reader.
    pub fn dropped_events(&self) -> usize {
        self.shared.dropped_events.load(Ordering::SeqCst)
    }

    /// Accepts clients on `listener`; their events carry `tag`.
    pub fn listen(&self, listener: Listener, tag: u64) {
        // dropped with the handle's `close` or `shutdown`, which ends the listener and its connections
        let task = saman::spawn("proxy-serve", serve(self.shared.clone(), listener, tag));
        lock(&self.shared.listeners)
            .entry(tag)
            .or_default()
            .push(task);
    }

    /// Drops the listeners of `tag` and every connection they accepted.
    pub fn close(&self, tag: u64) {
        // dropping a task ends it
        drop(
            lock(&self.shared.listeners)
                .remove(&tag)
                .unwrap_or_default(),
        );
        lock(&self.shared.said).retain(|e| e.tag() != tag);
    }

    /// Lets the questions of `tag` (its `WebOff` and `Private` events) be said again: the caller's answer changed
    /// (a card settled, a grant ended), so the next refusal of a target asks anew. The other events stay said once.
    pub fn forget_questions(&self, tag: u64) {
        lock(&self.shared.said).retain(|e| {
            e.tag() != tag || !matches!(e, ProxyEvent::WebOff { .. } | ProxyEvent::Private { .. })
        });
    }

    /// Adds `target` to the allowlist every listener shares.
    pub fn allow(&self, target: Target) {
        lock(&self.shared.allow).insert(target);
    }

    /// Removes `target` from the allowlist. Connections already spliced stay.
    pub fn deny(&self, target: &Target) {
        lock(&self.shared.allow).remove(target);
    }

    /// Drops every listener and connection.
    pub fn shutdown(&self) {
        // dropping a task ends it
        drop(lock(&self.shared.listeners).drain().collect::<Vec<_>>());
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// A client connection, from either kind of listener.
trait Client: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Client for T {}

/// One of the `max_conns` places; given back when the connection ends.
struct Slot(Arc<Shared>);

impl Slot {
    fn take(sh: &Arc<Shared>) -> Option<Slot> {
        sh.conns
            .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| {
                (n < sh.max_conns).then_some(n + 1)
            })
            .ok()
            .map(|_| Slot(sh.clone()))
    }
}

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.conns.fetch_sub(1, Ordering::SeqCst);
    }
}

/// The accept loop of one listener. Its connections live in its `JoinSet`, so aborting it ends them too.
async fn serve(sh: Arc<Shared>, mut listener: Listener, tag: u64) {
    let mut conns = JoinSet::new();
    loop {
        tokio::select! {
            accepted = accept(&mut listener) => match accepted {
                Ok(Some((client, gone))) => {
                    // the place is taken here, in accept order, so the cap holds however the tasks run
                    let slot = Slot::take(&sh);
                    let sh = sh.clone();
                    let work = async move {
                        match slot {
                            Some(slot) => handle(sh, client, tag, slot).await,
                            None => answer(client, FORBIDDEN).await,
                        }
                    };
                    // a relayed client that is gone ends its work wherever it is (the head, the resolve, the
                    // connects, the copy), dropping the upstream and the place with it
                    conns.spawn(async move {
                        tokio::select! {
                            () = work => {}
                            () = gone => {}
                        }
                    });
                }
                // a relay channel that ended: its connections end with the loop
                Ok(None) => return,
                // timer: deadline — out of descriptors and the like: no event says that one is free, so a pause of 50 ms
                // (one wait, then the next accept) keeps the loop from spinning
                Err(_) => stund::sleep(Duration::from_millis(50)).await,
            },
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
        }
    }
}

/// Resolves when a client is gone: a relayed stream's `gone`; never for a socket client.
type Gone = Pin<Box<dyn Future<Output = ()> + Send>>;

/// The next client and when it is gone; `None` when a relay channel has ended.
async fn accept(listener: &mut Listener) -> io::Result<Option<(Box<dyn Client>, Gone)>> {
    let never = || -> Gone { Box::pin(std::future::pending()) };
    let client: (Box<dyn Client>, Gone) = match listener {
        Listener::Unix(l) => (Box::new(l.accept().await?.0), never()),
        Listener::Tcp(l) => (Box::new(l.accept().await?.0), never()),
        Listener::Streams(rx) => {
            let Some(Relayed { io, gone }) = rx.recv().await else {
                return Ok(None);
            };
            let gone: Gone = Box::pin(async move {
                // signalled, or its sender dropped: either way the client is gone
                gone.await.unwrap_or_default();
            });
            (Box::new(io), gone)
        }
    };
    Ok(Some(client))
}

const FORBIDDEN: &str = "403 Forbidden";
const BAD_REQUEST: &str = "400 Bad Request";
const BAD_GATEWAY: &str = "502 Bad Gateway";

/// Answers `status` with no body and closes.
async fn answer(mut client: Box<dyn Client>, status: &str) {
    let text = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    if client.write_all(text.as_bytes()).await.is_ok()
        && let Err(e) = client.shutdown().await
    {
        tracing::debug!(error = %e, "a client's close failed");
    }
}

/// Sends `event` unless it was sent before. It goes before the client's answer, so a refused client implies a queued
/// event, unless the channel was full (then it is dropped and counted).
async fn say(sh: &Shared, event: ProxyEvent) {
    if lock(&sh.said).insert(event.clone()) {
        // never waits: a reader that stopped draining must not hold refused clients (and their places). A dropped
        // event is counted, and forgotten as said so that a repeat can say it again.
        if let Err(mpsc::error::TrySendError::Full(e)) = sh.events.try_send(event) {
            lock(&sh.said).remove(&e);
            sh.dropped_events.fetch_add(1, Ordering::SeqCst);
        }
    }
}

async fn refuse(
    sh: &Shared,
    client: Box<dyn Client>,
    tag: u64,
    target: String,
    why: RefuseWhy,
    status: &str,
) {
    say(sh, ProxyEvent::Refused { tag, target, why }).await;
    answer(client, status).await;
}

/// The request's target as said in an event: at most 256 bytes, everything outside printable ASCII escaped.
fn shown(raw: &[u8]) -> String {
    raw[..raw.len().min(256)].escape_ascii().to_string()
}

enum Head {
    /// The head is `buf[..end]`; what follows its blank line came early and goes upstream first.
    Done(usize),
    Socks,
    TooLarge,
    Gone,
}

/// Reads at most `max` bytes until the head's blank line. A SOCKS greeting is known by its first byte.
async fn read_head(client: &mut Box<dyn Client>, buf: &mut [u8]) -> (Head, usize) {
    let mut len = 0;
    loop {
        if len == buf.len() {
            return (Head::TooLarge, len);
        }
        match client.read(&mut buf[len..]).await {
            Ok(0) | Err(_) => return (Head::Gone, len),
            Ok(n) => {
                let from = len.saturating_sub(3);
                len += n;
                if matches!(buf[0], 0x04 | 0x05) {
                    return (Head::Socks, len);
                }
                if let Some(i) = buf[from..len].windows(4).position(|w| w == b"\r\n\r\n") {
                    return (Head::Done(from + i), len);
                }
            }
        }
    }
}

/// The target of a head's request line, which must be exactly `CONNECT target HTTP/1.x`, one space each. `head` is the
/// bytes before the blank line.
pub(crate) fn connect_request(head: &[u8]) -> Option<&[u8]> {
    let line = &head[..head
        .windows(2)
        .position(|w| w == b"\r\n")
        .unwrap_or(head.len())];
    line.strip_prefix(b"CONNECT ").and_then(|rest| {
        let sp = rest.iter().position(|&c| c == b' ')?;
        matches!(&rest[sp + 1..], b"HTTP/1.1" | b"HTTP/1.0").then_some(&rest[..sp])
    })
}

/// For the `connect_head` fuzz target: the head's end as [`read_head`] finds it, then [`connect_request`].
#[cfg(feature = "fuzzing")]
pub fn fuzz_connect_head(buf: &[u8]) -> Option<&[u8]> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    connect_request(&buf[..end])
}

/// A plain-HTTP request in absolute-form, as the web policy forwards it.
pub(crate) struct Absolute<'a> {
    method: &'a [u8],
    /// The target's text: the URI's `host[:port]`, with `:80` added when it names no port.
    target: Vec<u8>,
    /// The origin-form request target: the URI's path and query, `/` when it has no path.
    path: Vec<u8>,
    version: &'a [u8],
    /// The header lines that go upstream, each without its CRLF.
    kept: Vec<&'a [u8]>,
}

/// An HTTP token character (RFC 9110 §5.6.2).
fn tchar(c: u8) -> bool {
    c.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&c)
}

/// `b` split at each CRLF.
fn crlf_lines(mut b: &[u8]) -> Vec<&[u8]> {
    let mut lines = Vec::new();
    while let Some(i) = b.windows(2).position(|w| w == b"\r\n") {
        lines.push(&b[..i]);
        b = &b[i + 2..];
    }
    lines.push(b);
    lines
}

/// `head` (the bytes before the blank line) as `METHOD http://HOST[:PORT][/PATH] HTTP/1.x`, one space each, and its
/// header lines. `None` for anything else: another scheme (`https://` among them), userinfo, a fragment, an obsolete
/// line folding, a bare CR or LF, a NUL, a byte outside printable ASCII in the request target, a header line that is
/// not `name: value`. The received `Host`, `Connection` and every name it lists, `Keep-Alive`, `TE`, `Upgrade` and
/// `Proxy-*` are not kept.
pub(crate) fn absolute_request(head: &[u8]) -> Option<Absolute<'_>> {
    let lines = crlf_lines(head);
    if lines
        .iter()
        .any(|l| l.iter().any(|&c| matches!(c, b'\r' | b'\n' | 0)))
    {
        return None;
    }
    let parts: Vec<&[u8]> = lines[0].split(|&c| c == b' ').collect();
    let &[method, uri, version] = parts.as_slice() else {
        return None;
    };
    if method.is_empty()
        || !method.iter().all(|&c| tchar(c))
        || !matches!(version, b"HTTP/1.1" | b"HTTP/1.0")
    {
        return None;
    }
    let rest = uri
        .get(..7)
        .filter(|s| s.eq_ignore_ascii_case(b"http://"))
        .map(|_| &uri[7..])?;
    if rest.contains(&b'#') || !rest.iter().all(|c| (0x21..=0x7e).contains(c)) {
        return None;
    }
    let cut = rest
        .iter()
        .position(|&c| c == b'/' || c == b'?')
        .unwrap_or(rest.len());
    let (authority, path) = rest.split_at(cut);
    if authority.is_empty() || authority.contains(&b'@') {
        return None;
    }
    let after_v6 = authority
        .iter()
        .rposition(|&c| c == b']')
        .map_or(authority, |i| &authority[i + 1..]);
    let mut target = authority.to_vec();
    if !after_v6.contains(&b':') {
        target.extend_from_slice(b":80");
    }
    let path = match path.first() {
        None => b"/".to_vec(),
        Some(b'?') => [&b"/"[..], path].concat(),
        Some(_) => path.to_vec(),
    };

    let mut named: Vec<(Vec<u8>, &[u8])> = Vec::new();
    for line in &lines[1..] {
        let colon = line.iter().position(|&c| c == b':')?;
        let name = &line[..colon];
        if name.is_empty() || !name.iter().all(|&c| tchar(c)) {
            return None;
        }
        named.push((name.to_ascii_lowercase(), line));
    }
    let listed: HashSet<Vec<u8>> = named
        .iter()
        .filter(|(n, _)| n == b"connection")
        .flat_map(|(_, line)| line[b"connection:".len()..].split(|&c| c == b','))
        .map(|t| t.trim_ascii().to_ascii_lowercase())
        .filter(|t| !t.is_empty())
        .collect();
    let kept = named
        .into_iter()
        .filter(|(n, _)| {
            !(n.starts_with(b"proxy-")
                || matches!(
                    n.as_slice(),
                    b"host" | b"connection" | b"keep-alive" | b"te" | b"upgrade"
                )
                || listed.contains(n))
        })
        .map(|(_, line)| line)
        .collect();
    Some(Absolute {
        method,
        target,
        path,
        version,
        kept,
    })
}

/// The head that goes upstream: origin-form, `Host` from the target (without the port when it is 80), the kept
/// headers in their order, `Connection: close`, the blank line.
fn rewrite(a: &Absolute, target: &Target) -> Vec<u8> {
    let host = match (&target.host, target.port) {
        (Host::Name(n), 80) => n.clone(),
        (Host::V4(v4), 80) => v4.to_string(),
        (Host::V6(v6), 80) => format!("[{v6}]"),
        _ => target.to_string(),
    };
    let mut out = Vec::with_capacity(256);
    let line: [&[u8]; 8] = [
        a.method,
        b" ",
        &a.path,
        b" ",
        a.version,
        b"\r\nHost: ",
        host.as_bytes(),
        b"\r\n",
    ];
    for part in line {
        out.extend_from_slice(part);
    }
    for line in &a.kept {
        out.extend_from_slice(line);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"Connection: close\r\n\r\n");
    out
}

/// For the `absolute_head` fuzz target: the head's end as [`read_head`] finds it, [`absolute_request`], the target
/// through `parse_target`, then the rewritten head.
#[cfg(feature = "fuzzing")]
pub fn fuzz_absolute_head(buf: &[u8]) -> Option<Vec<u8>> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let a = absolute_request(&buf[..end])?;
    let target = parse_target(std::str::from_utf8(&a.target).ok()?).ok()?;
    Some(rewrite(&a, &target))
}

/// One client: its head, the checks, the upstream, the splice.
async fn handle(sh: Arc<Shared>, mut client: Box<dyn Client>, tag: u64, _slot: Slot) {
    let mut buf = vec![0u8; sh.max_head];
    let (head, len) = match stund::timeout(sh.head_timeout, read_head(&mut client, &mut buf)).await
    {
        Ok(r) => r,
        // too slow is refused like too large
        Err(_) => (Head::TooLarge, 0),
    };
    let end = match head {
        Head::Done(end) => end,
        Head::Socks | Head::Gone => return,
        Head::TooLarge => {
            return refuse(
                &sh,
                client,
                tag,
                String::new(),
                RefuseWhy::BadRequest,
                BAD_REQUEST,
            )
            .await;
        }
    };
    let early = &buf[end + 4..len];
    let head = &buf[..end];
    // `CONNECT target`, or under the web policy a plain-HTTP absolute-form request
    let connect = connect_request(head);
    let absolute = match (connect, &sh.policy) {
        (None, Policy::Web(_)) => absolute_request(head),
        // a job's absolute-form only to the reserved name: a listed target stays CONNECT only (400 below)
        (None, p @ Policy::Job(_)) => absolute_request(head).filter(|a| {
            std::str::from_utf8(&a.target)
                .ok()
                .and_then(|t| parse_target(t).ok())
                .is_some_and(|t| by_web_rules(p, &t))
        }),
        _ => None,
    };
    let raw: &[u8] = match (&absolute, connect) {
        (Some(a), _) => &a.target,
        (None, Some(r)) if !r.is_empty() => r,
        _ => {
            return refuse(
                &sh,
                client,
                tag,
                String::new(),
                RefuseWhy::BadRequest,
                BAD_REQUEST,
            )
            .await;
        }
    };
    let text = match std::str::from_utf8(raw) {
        Ok(t) if t.bytes().all(|c| (0x21..=0x7e).contains(&c)) => t,
        _ => {
            return refuse(
                &sh,
                client,
                tag,
                shown(raw),
                RefuseWhy::NotAscii,
                BAD_REQUEST,
            )
            .await;
        }
    };
    let target = match parse_target(text) {
        Ok(t) => t,
        Err(TargetError::Wildcard) => {
            return refuse(&sh, client, tag, shown(raw), RefuseWhy::Wildcard, FORBIDDEN).await;
        }
        Err(TargetError::NotAscii) => {
            return refuse(
                &sh,
                client,
                tag,
                shown(raw),
                RefuseWhy::NotAscii,
                BAD_REQUEST,
            )
            .await;
        }
        Err(_) => {
            return refuse(
                &sh,
                client,
                tag,
                shown(raw),
                RefuseWhy::BadRequest,
                BAD_REQUEST,
            )
            .await;
        }
    };

    let route = match &sh.policy {
        Policy::Web(w) | Policy::Job(w) if by_web_rules(&sh.policy, &target) => {
            web(&sh, w, tag, &target).await.map(Route::Direct)
        }
        _ => allowlisted(&sh, tag, &target).await,
    };
    let route = match route {
        Ok(a) => a,
        Err(s) => return stop(&sh, client, s).await,
    };

    let opened = match route {
        Route::Direct(addrs) => match dial(&sh, addrs).await {
            Ok(s) => Some((s, Vec::new())),
            Err(why) => return stop(&sh, client, unreached(tag, &target, why)).await,
        },
        Route::Upstream => through(&sh, &target).await,
    };
    let Some((mut upstream, ahead)) = opened else {
        return answer(client, BAD_GATEWAY).await;
    };
    if matches!(sh.policy, Policy::Web(_)) || sh.report_reached {
        let host = host_of(&target);
        say(&sh, ProxyEvent::Reached { tag, host }).await;
    }
    // CONNECT: the 200 to the client; absolute-form: the rewritten head to the upstream. Then the early bytes.
    let started = match &absolute {
        None => client
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
            .await
            .is_ok(),
        Some(a) => upstream.write_all(&rewrite(a, &target)).await.is_ok(),
    };
    // what the user's proxy sent with its answer counts too
    let early_in = sh.received.fetch_add(ahead.len() as u64, Ordering::SeqCst) + ahead.len() as u64;
    if !started
        || sh.byte_limit.is_some_and(|max| early_in > max)
        || client.write_all(&ahead).await.is_err()
        || upstream.write_all(early).await.is_err()
    {
        return;
    }
    // both ways as they are; each side's EOF is passed on as a half-close
    let last = Arc::new(AtomicU64::new(0));
    let began = stund::now();
    let mut client = Active::new(client, last.clone(), began);
    let mut upstream = Active::new(upstream, last.clone(), began);
    if let Some(max) = sh.byte_limit {
        upstream = upstream.capped(sh.received.clone(), max);
    }
    let copy = tokio::io::copy_bidirectional(&mut client, &mut upstream);
    tokio::pin!(copy);
    loop {
        let idle_at = began + Duration::from_millis(last.load(Ordering::Relaxed)) + sh.idle_timeout;
        tokio::select! {
            _ = &mut copy => return,
            // timer: peer-may-vanish — a silent peer sends no notice; the idle limit ends the tunnel
            () = stund::sleep(idle_at.saturating_sub(stund::now())) => {
                // no byte since `idle_at - idle_timeout`: end it (the place goes back when this returns)
                if stund::now() >= began + Duration::from_millis(last.load(Ordering::Relaxed)) + sh.idle_timeout {
                    return;
                }
            }
        }
    }
}

/// How an allowed target is reached.
enum Route {
    Direct(Vec<SocketAddr>),
    /// Through [`ProxyConfig::upstream`].
    Upstream,
}

/// TARGET's name or address, without the port.
fn host_of(target: &Target) -> String {
    match &target.host {
        Host::Name(n) => n.clone(),
        Host::V4(a) => a.to_string(),
        Host::V6(a) => a.to_string(),
    }
}

/// The end of a request whose TARGET could not be reached: 502, its event, and a warning in the log.
fn unreached(tag: u64, target: &Target, why: FailWhy) -> Stop {
    let host = host_of(target);
    tracing::warn!(%host, port = target.port, "the proxy could not reach a host: {why}");
    Stop::Say(ProxyEvent::Failed { tag, host, why }, BAD_GATEWAY)
}

/// The addresses of NAME, at least one. A lookup that fails or gives none is asked once more, and both asks are under
/// one [`ProxyConfig::connect_timeout`]. The caller judges the answer it gets, so the second one passes every check.
async fn lookup(sh: &Shared, name: &str, port: u16) -> Result<Vec<SocketAddr>, FailWhy> {
    let both = async {
        let mut why = FailWhy::LookupFailed;
        for _ in 0..2 {
            why = match sh.resolver.resolve(name, port).await {
                Ok(all) if !all.is_empty() => return Ok(all),
                Ok(_) => FailWhy::LookupEmpty,
                Err(e) => {
                    tracing::debug!(host = name, error = %e, "a name lookup failed");
                    FailWhy::LookupFailed
                }
            };
        }
        Err(why)
    };
    // timer: deadline — a resolver that never answers gives no event
    match stund::real::timeout(sh.connect_timeout, both).await {
        Ok(got) => got,
        Err(_) => Err(FailWhy::LookupFailed),
    }
}

/// A connection to the first of ADDRS that answers. When none does, each one that failed before its
/// [`ProxyConfig::connect_timeout`] was over is tried once more, in the time that is left of it.
async fn dial(sh: &Shared, addrs: Vec<SocketAddr>) -> Result<TcpStream, FailWhy> {
    let mut again = Vec::new();
    for a in addrs {
        let began = stund::now();
        // a connect that never completes (a blackhole) is that address failing
        // timer: deadline — a blackhole address never answers; the connect has its own bound
        match stund::real::timeout(sh.connect_timeout, (sh.connect)(a)).await {
            Ok(Ok(s)) => return Ok(s),
            Ok(Err(e)) => {
                tracing::debug!(address = %a, error = %e, "a connect failed");
                let spent = stund::now().saturating_sub(began);
                again.push((a, sh.connect_timeout.saturating_sub(spent)));
            }
            Err(_) => {}
        }
    }
    let why = if again.is_empty() {
        FailWhy::ConnectTimedOut
    } else {
        FailWhy::ConnectFailed
    };
    for (a, left) in again {
        // timer: deadline — the rest of this address's bound
        if let Ok(Ok(s)) = stund::real::timeout(left, (sh.connect)(a)).await {
            return Ok(s);
        }
    }
    Err(why)
}

/// A tunnel to TARGET through the user's proxy, and the bytes that came after its answer. Its name, the connection and
/// its answer go under one limit; why it failed is kept for [`ProxyHandle::upstream_failure`].
async fn through(sh: &Shared, target: &Target) -> Option<(TcpStream, Vec<u8>)> {
    let up = sh.upstream.as_ref()?;
    let tunnel = async {
        let addrs = match &up.at.host {
            Host::V4(a) => vec![SocketAddr::new(IpAddr::V4(*a), up.at.port)],
            Host::V6(a) => vec![SocketAddr::new(IpAddr::V6(*a), up.at.port)],
            Host::Name(n) => lookup(sh, n, up.at.port)
                .await
                .map_err(|_| UpstreamFailure::Unreachable)?,
        };
        let mut stream = dial(sh, addrs)
            .await
            .map_err(|_| UpstreamFailure::Unreachable)?;
        let ahead = up.tunnel(&mut stream, target, sh.max_head).await?;
        Ok::<_, UpstreamFailure>((stream, ahead))
    };
    // timer: deadline — a proxy that accepts and then says nothing gives no event
    let got = match stund::real::timeout(sh.upstream_timeout, tunnel).await {
        Ok(got) => got,
        Err(_) => Err(UpstreamFailure::TimedOut),
    };
    match got {
        Ok(tunnel) => Some(tunnel),
        Err(why) => {
            tracing::warn!("no tunnel through the user's proxy: {why}");
            *lock(&sh.upstream_failure) = Some(why);
            None
        }
    }
}

/// How a request ends without an upstream.
enum Stop {
    /// Say the event (once), then answer the status.
    Say(ProxyEvent, &'static str),
    /// Answer the status only.
    Answer(&'static str),
}

async fn stop(sh: &Shared, client: Box<dyn Client>, s: Stop) {
    match s {
        Stop::Say(event, status) => {
            say(sh, event).await;
            answer(client, status).await;
        }
        Stop::Answer(status) => answer(client, status).await,
    }
}

/// Whether a suffix entry lets `target` through: a name under the suffix on its port, and not a pinned name (a pinned
/// name reaches an address that is not public, so only an exact entry may open it).
fn suffix_allows(sh: &Shared, target: &Target) -> bool {
    let Host::Name(name) = &target.host else {
        return false;
    };
    if sh.pinned.iter().any(|(n, _)| n == name) {
        return false;
    }
    sh.suffix
        .iter()
        .any(|(s, p)| *p == target.port && name_under(name, s))
}

/// [`Policy::Allowlist`]: where to connect, decided once: the literal, the pin, or the public part of one DNS answer,
/// always on the target's port. Nothing is resolved again.
async fn allowlisted(sh: &Shared, tag: u64, target: &Target) -> Result<Route, Stop> {
    let private = || {
        let target = target.to_string();
        let why = RefuseWhy::Private;
        Stop::Say(ProxyEvent::Refused { tag, target, why }, FORBIDDEN)
    };
    // An address that is not public is never reached as a literal, listed or not, and never offered on a card.
    let literal = match target.host {
        Host::V4(a) => Some(IpAddr::V4(a)),
        Host::V6(a) => Some(IpAddr::V6(a)),
        Host::Name(_) => None,
    };
    if literal.is_some_and(|ip| !is_public(ip)) {
        return Err(private());
    }
    let pinned = match &target.host {
        Host::Name(name) => sh.pinned.iter().find(|(n, _)| n == name),
        _ => None,
    };
    // `localhost` is this machine and a metadata service's name is that service, whatever a resolver, here or at the
    // user's proxy, says of them
    if pinned.is_none()
        && matches!(&target.host, Host::Name(n)
            if n == "localhost" || n.ends_with(".localhost") || METADATA_NAMES.contains(&n.as_str()))
    {
        return Err(private());
    }
    if !lock(&sh.allow).contains(target) && !suffix_allows(sh, target) {
        let target = target.clone();
        return Err(Stop::Say(ProxyEvent::Denied { tag, target }, FORBIDDEN));
    }
    if let Some((_, ip)) = pinned {
        return Ok(Route::Direct(vec![SocketAddr::new(*ip, target.port)]));
    }
    if sh.upstream.as_ref().is_some_and(|u| !u.bypasses(target)) {
        // the name is tried here: one that leads to a private address is refused; one that does not resolve here is
        // the user's proxy to judge
        if let Host::Name(name) = &target.host
            // timer: deadline — a resolver that never answers gives no event
            && let Ok(Ok(all)) =
                stund::real::timeout(sh.connect_timeout, sh.resolver.resolve(name, target.port))
                    .await
            && all.iter().any(|a| !is_public(a.ip()))
        {
            return Err(private());
        }
        return Ok(Route::Upstream);
    }
    let Host::Name(name) = &target.host else {
        return Ok(Route::Direct(
            literal
                .map(|ip| SocketAddr::new(ip, target.port))
                .into_iter()
                .collect(),
        ));
    };
    let all = lookup(sh, name, target.port)
        .await
        .map_err(|why| unreached(tag, target, why))?;
    let public: Vec<SocketAddr> = all
        .iter()
        .filter(|a| is_public(a.ip()))
        .map(|a| SocketAddr::new(a.ip(), target.port))
        .collect();
    if public.is_empty() {
        return Err(private());
    }
    Ok(Route::Direct(public))
}

/// [`Policy::Web`]: `pre_resolve`, one DNS question for a name, then `judge` on the state as it is now. The answer
/// judged is the one connected to.
async fn web(
    sh: &Shared,
    w: &WebState,
    tag: u64,
    target: &Target,
) -> Result<Vec<SocketAddr>, Stop> {
    let refused = |why| {
        let target = target.to_string();
        Stop::Say(ProxyEvent::Refused { tag, target, why }, FORBIDDEN)
    };
    let answer = match w.with_ctx(target, |ctx| pre_resolve(target, ctx)) {
        Pre::Refuse(why) => return Err(refused(why)),
        Pre::Fixed(addrs) => addrs,
        Pre::Resolve => {
            let Host::Name(name) = &target.host else {
                return Err(Stop::Answer(BAD_GATEWAY));
            };
            lookup(sh, name, target.port)
                .await
                .map_err(|why| unreached(tag, target, why))?
        }
    };
    match w.with_ctx(target, |ctx| judge(target, &answer, ctx)) {
        Judgement::Connect(addrs) if !addrs.is_empty() => Ok(addrs),
        Judgement::Connect(_) => Err(Stop::Answer(BAD_GATEWAY)),
        Judgement::WebOff => {
            let target = target.clone();
            Err(Stop::Say(ProxyEvent::WebOff { tag, target }, FORBIDDEN))
        }
        Judgement::Private { addr, class } => {
            let asked = target.clone();
            let event = ProxyEvent::Private {
                tag,
                asked,
                addr,
                class,
            };
            Err(Stop::Say(event, FORBIDDEN))
        }
        Judgement::Refuse(why) => Err(refused(why)),
    }
}

#[cfg(test)]
mod tests;
