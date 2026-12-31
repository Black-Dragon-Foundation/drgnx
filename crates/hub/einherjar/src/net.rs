//! A session's network on the hub's side (`docs/develop/hub.md`, "Sessions and their sockets"): every session whose
//! network cell is provider-only or provider-and-packages gets its own provider proxy, Gleipnir's CONNECT-only
//! allowlist proxy (`gleipnir::net::proxy`), on `<session dir>/proxy.sock`, which the sandbox's relay port reaches.
//! The allowlist is [`provider_hosts`]: the hosts of the profile's providers, its CLI's own hosts ([`CLI_HOSTS`]) and
//! the `agents-net-hosts` tier of its cell.  A host the proxy denies becomes a store event (`proxy-denied`, once per
//! host per session), never a card.  The proxy is bound before the agent spawns and goes with the session
//! ([`SessionNet`]'s drop), a failed start included.  A session with the browser also gets its web proxy and its CDP
//! broker the same way ([`start_browser`]); one whose cell allows a browser the host cannot give raises one notice
//! per reason per hub run ([`no_browser_notice`]).

use crate::browser::broker::BrokerHandle;
use crate::coord::Writer;
use crate::host::Host;
use crate::launch::NetCell;
use crate::settings::AgentProfile;
use crate::settings::NetHosts;
use crate::settings::profiles::Provider;
use gleipnir::net::host::{Target, parse_target};
use gleipnir::net::proxy::{self, ProxyEvent, ProxyHandle};
use runstav::methods::gateway::ProviderConfig;
use std::io;
use std::net::IpAddr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

/// The hosts each subscription CLI reaches on its own, whatever its profile says:
/// - claude: the API, and `platform.claude.com`, where the OAuth token of a claude.ai or Console login is refreshed
///   (Claude Code's "Network access requirements", code.claude.com/docs/en/network-config);
/// - codex: the API, `chatgpt.com` (a ChatGPT login's backend), and `auth.openai.com`, where that login's token is
///   refreshed (`REFRESH_TOKEN_URL` in codex-rs/login/src/auth/manager.rs); a gateway Codex profile
///   (`las::codex_gateway`) gets none of them;
/// - agy: the Gemini API, Google's token refresh and the Antigravity model service (below);
///
/// Optional traffic (telemetry, error reports, updates, the login pages a browser opens) is left out: it is denied and
/// shows as a `proxy-denied` event.
pub const CLI_HOSTS: &[(Provider, &[&str])] = &[
    (
        Provider::Claude,
        &["api.anthropic.com:443", "platform.claude.com:443"],
    ),
    (
        Provider::Codex,
        &[
            "api.openai.com:443",
            "chatgpt.com:443",
            "auth.openai.com:443",
        ],
    ),
    // agy: the Gemini API (for `gemini-api-key`), Google's token refresh, and the Antigravity model service a Google
    // login talks to (`daily-cloudcode-pa`, seen in a live `agy` 1.5.20 prompt). Its optional hosts (`aicode`,
    // `www.googleapis.com`, telemetry on `play.googleapis.com`, the avatar on `lh3.googleusercontent.com`) are
    // denied: a prompt ends without them
    (
        Provider::Agy,
        &[
            "generativelanguage.googleapis.com:443",
            "oauth2.googleapis.com:443",
            "daily-cloudcode-pa.googleapis.com:443",
        ],
    ),
];

/// What session P's provider proxy allows under the network cell NET: the base `host:port` of each of PROVIDERS (the
/// `config/providers` entries the profile's gateway chain names; none for a profile without `:ai`), the hosts of the
/// CLI it starts ([`CLI_HOSTS`]), and the `agents-net-hosts` tier of NET in HOSTS (`sandbox::allowed_hosts`).  Each
/// once, in that order; an entry that is not an exact `host:port` is left out.  `NetCell::Open` gets none: such a
/// session shares the host's network and has no proxy.
pub fn provider_hosts(
    p: &AgentProfile,
    providers: &[ProviderConfig],
    hosts: &NetHosts,
    net: NetCell,
) -> Vec<Target> {
    // a program of an extension reaches the hosts of its card and no other
    if let Some(of) = &p.extension {
        return of
            .hosts
            .iter()
            .filter_map(|h| parse_target(h).ok())
            .collect();
    }
    if net == NetCell::Open {
        return Vec::new();
    }
    let mut out: Vec<Target> = Vec::new();
    let mut add = |t: Option<Target>| {
        if let Some(t) = t
            && !out.contains(&t)
        {
            out.push(t);
        }
    };
    for c in providers {
        add(base_target(c.base.as_str()));
    }
    // a gateway Codex profile signs in through the gateway: no OpenAI or ChatGPT host
    let cli = p
        .provider()
        .filter(|_| !las::codex_gateway(p))
        .and_then(|k| CLI_HOSTS.iter().find(|(c, _)| *c == k));
    for h in cli.map(|(_, h)| *h).unwrap_or_default() {
        add(parse_target(h).ok());
    }
    // Kimi Code on the user's own sign-in talks to Kimi's model service and sign-in host itself
    if las::kimi_user_login(p) {
        for h in las::KIMI_LOGIN_HOSTS {
            add(parse_target(h).ok());
        }
    }
    for h in crate::sandbox::allowed_hosts(net, hosts) {
        add(parse_target(&h).ok());
    }
    out
}

/// Session SID's network for PROFILE under the cell NET, bound in its session dir (made when it is not there, as the
/// sandbox spec makes it, so the relay's socket is this one): none for `NetCell::Open`.  The providers are those the
/// profile's gateway chain names in the provider table in effect.
pub async fn start_session(
    front: &dyn Host,
    profile: &AgentProfile,
    sid: &str,
    net: NetCell,
) -> io::Result<Option<SessionNet>> {
    let net = match profile.extension {
        Some(_) => NetCell::ProviderOnly,
        None => net,
    };
    if net == NetCell::Open {
        return Ok(None);
    }
    let chain: Vec<String> = super::session::gateway_chain(front, profile)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    let cur = front.settings().current();
    let providers: Vec<ProviderConfig> = cur
        .loaded
        .providers
        .iter()
        .filter(|c| chain.iter().any(|id| id == c.id.as_str()))
        .cloned()
        .collect();
    let allow = provider_hosts(
        profile,
        &providers,
        &cur.loaded.values.agents_net_hosts,
        net,
    );
    let env = front.shell_env().paths_env();
    let at = sid.to_owned();
    let dir = crate::clock::blocking(move |b| {
        runstav::paths::make_session_dir(b, &env, &runstav::paths::socket_path(b, &env), &at)
    })
    .await
    .map_err(io::Error::other)??;
    let pinned = pins(&cur.loaded.values);
    SessionNet::start(&dir, sid, allow, pinned, Some(front.writer().clone()))
        .await
        .map(Some)
}

/// A provider's base URL as the `host:port` a CONNECT names: the URL's host, and its port or the scheme's (443 for
/// https, 80 for http).
fn base_target(url: &str) -> Option<Target> {
    let (scheme, rest) = url.split_once("://")?;
    let default = match scheme.to_ascii_lowercase().as_str() {
        "https" => 443,
        "http" => 80,
        _ => return None,
    };
    let auth = rest.split(['/', '?']).next()?;
    let has_port = match auth.rfind(']') {
        Some(i) => auth[i..].contains(':'),
        None => auth.contains(':'),
    };
    let t = if has_port {
        auth.to_string()
    } else {
        format!("{auth}:{default}")
    };
    parse_target(&t).ok()
}

/// One session's network: its provider proxy, the socket it listens on, and the task that records what it denies;
/// for a session with the browser ([`start_browser`]) also its web proxy, its CDP broker on `cdp.sock`, the broker's
/// end of the browser host's socketpair and the memory watch.  Its owner ends it ([`SessionNet::end`]): the listeners,
/// every connection and the socketpair close (so the browser host stops Chromium and exits), and the sockets go (when
/// they are still this one's), removed on a blocking thread.  A drop does no file work: an unended one is a bug it reports
/// (on a panic's unwinding it cleans up, as the end would).
pub struct SessionNet {
    provider: ProxyHandle,
    socket: PathBuf,
    /// The socket's (dev, inode), so its end never removes a later session's socket on the same path.
    bound: (u64, u64),
    tasks: JoinSet<()>,
    /// The browser's web proxy on `web.sock` (`crate::web::start_web`), for a session with a browser.
    web: Option<crate::web::WebProxy>,
    /// The browser's CDP broker, and its socket with its (dev, inode).
    broker: Option<(Arc<BrokerHandle>, PathBuf, (u64, u64))>,
    /// A test launch's far end of the socketpair, held so its broker's host never ends (no browser is behind it).
    #[allow(dead_code, reason = "held for the session's life; dropped with it")]
    held: Option<std::os::unix::net::UnixStream>,
    /// The guard of Antigravity CLI's keyring entry on `secrets.sock` (`crate::agy_guard`), for a session whose plan asks
    /// for it (`LaunchPlan::secrets_bus`).
    guard: Option<crate::agy_guard::Guard>,
    /// The private view of a chat's project.
    view: Option<crate::view_server::ViewServer>,
    /// [`SessionNet::end`] ran.
    ended: bool,
}

impl SessionNet {
    /// Whether the session has the browser's web proxy: then it can use the internet.
    pub fn has_web(&self) -> bool {
        self.web.is_some()
    }
}

/// What a session with the browser brings from its launch to [`start_browser`]: the hub's end of the browser host's
/// socketpair, the session's CDP secret, and its scope's unit (with a user systemd).
pub struct BrowserHub {
    pub hub: std::os::unix::net::UnixStream,
    pub secret: crate::browser::Secret,
    pub unit: Option<String>,
    /// A test launch has no browser host: the far end, kept for the session's life.
    pub held: Option<std::os::unix::net::UnixStream>,
}

/// Session SID's browser on the hub's side, in its network NET (bound before the spawn, like the provider proxy):
/// its web proxy on `web.sock`, and its CDP broker on `cdp.sock` (0600) for the browser host at the other end of
/// B's socketpair.  The broker's gate is the session's `browser` cell (WHO in its plan and project), asked at each
/// websocket upgrade; its limits are `agents-browser-max-message` and `agents-browser-idle`.  With a scope (B's
/// unit), the memory watch stops the browser above `agents-browser-memory-high` percent of `agents-session-memory`.
pub async fn start_browser(
    front: &dyn Host,
    net: &mut SessionNet,
    sid: &str,
    who: norn::matrix::Who,
    b: BrowserHub,
) -> io::Result<()> {
    start_browser_with(front, net, sid, who, b, None).await
}

/// What the doctor's check changes in a browser session's start: a gate of its own (the throwaway session asks no
/// card) and a channel for the browser's stderr lines.
pub struct CheckHooks {
    pub gate: crate::browser::broker::GateFn,
    pub stderr: mpsc::UnboundedSender<String>,
}

/// [`start_browser`], with the check's hooks when it is the doctor's throwaway session.
pub async fn start_browser_with(
    front: &dyn Host,
    net: &mut SessionNet,
    sid: &str,
    who: norn::matrix::Who,
    b: BrowserHub,
    check: Option<CheckHooks>,
) -> io::Result<()> {
    use crate::browser::broker::{self, BrokerCfg, GateFn};
    let dir = net
        .socket
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| io::Error::other("the session's proxy socket has no dir"))?;
    let ctx = crate::matrix_gate::ActionCtx::of_session(&front.runs().scopes(), sid);
    let web = crate::web::start_web(sid, &dir, ctx.clone(), who.clone(), front).await?;
    net.set_web(web);
    let cdp = dir.join(runstav::paths::SESSION_CDP_SOCKET);
    let listener = stofn::socket::bind_socket_async(&cdp).await?;
    let at = cdp.clone();
    let m = crate::clock::blocking(move |b| eitri::fs::symlink_metadata(b, &at))
        .await
        .map_err(io::Error::other)??;
    b.hub.set_nonblocking(true)?;
    let host = tokio::net::UnixStream::from_std(b.hub)?;
    let cur = front.settings().current();
    let v = &cur.loaded.values;
    let (gate, settings, writer) = (
        front.matrix().clone(),
        front.settings().clone(),
        front.writer().clone(),
    );
    let ask: GateFn = Arc::new(move || {
        let (g, s, w, who, ctx) = (
            gate.clone(),
            settings.clone(),
            writer.clone(),
            who.clone(),
            ctx.clone(),
        );
        Box::pin(async move {
            g.decide(&s, &w, who, runstav::methods::matrix::Action::Browser, ctx)
                .await
        }) as mimir::BoxFuture<'static, crate::matrix_gate::Gate>
    });
    let (ask, stderr) = match check {
        Some(c) => (c.gate, Some(c.stderr)),
        None => (ask, None),
    };
    let (events, rx) = mpsc::channel(16);
    let broker = Arc::new(broker::start(
        BrokerCfg {
            sid: sid.to_string(),
            secret: b.secret.0,
            max_message: usize::try_from(v.agents_browser_max_message).unwrap_or(usize::MAX),
            idle: std::time::Duration::from_secs(v.agents_browser_idle),
            gate: ask,
            events,
            stderr,
        },
        listener,
        host,
    ));
    let who_sid = sid.to_string();
    net.tasks.spawn(async move {
        let mut rx = rx;
        while let Some(ev) = rx.recv().await {
            tracing::info!(sid = %who_sid, event = ?ev, "the session's browser");
        }
    });
    if let Some(unit) = b.unit {
        match crate::browser::memory_bytes(&v.agents_session_memory) {
            Some(cap) => {
                let high = v.agents_browser_memory_high;
                let weak = Arc::downgrade(&broker);
                net.tasks
                    .spawn(crate::browser::memory_watch(unit, cap, high, move || {
                        weak.upgrade().is_some_and(|b| {
                            b.stop("memory");
                            true
                        })
                    }));
            }
            None => tracing::warn!(sid, "no memory watch: agents-session-memory is not a size"),
        }
    }
    net.broker = Some((broker, cdp, (m.dev(), m.ino())));
    net.held = b.held;
    Ok(())
}

/// A session that starts without the browser its cell allows (N): the hub's notice, once per reason per hub run,
/// with the fix.  (A test launch is unsandboxed and never asks.)
#[cfg_attr(
    any(test, feature = "test-hooks", feature = "test-support"),
    allow(dead_code)
)]
pub fn no_browser_notice(front: &dyn Host, n: &crate::sandbox::NoBrowser) {
    let first = front.agent_hub().first_notice(n.kind);
    tracing::info!(why = %n.why, "a session starts without the agent browser");
    if first {
        front.broadcast(
            "notice",
            serde_json::json!({
                "source": "hub",
                "level": "warning",
                "key": format!("browser-{}", n.kind),
                "life": "event",
                "text": format!("Sessions start without the agent browser: {}. Fix: {}", n.why, n.fix),
            }),
        );
    }
}

impl SessionNet {
    /// Session SID's provider proxy in its session dir DIR, allowing ALLOW, with PINNED names resolved to a fixed
    /// address (none in a shipped build).  Each denied host is written once as a `proxy-denied` store event through
    /// WRITER (none: only logged).  The socket's (dev, inode) is read on a blocking thread.
    pub async fn start(
        dir: &Path,
        sid: &str,
        allow: Vec<Target>,
        pinned: Vec<(String, IpAddr)>,
        writer: Option<Writer>,
    ) -> io::Result<SessionNet> {
        let (tx, rx) = mpsc::channel(16);
        let provider = bind_provider(dir, allow, pinned, tx).await?;
        let socket = dir.join(runstav::paths::SESSION_PROXY_SOCKET);
        let at = socket.clone();
        let m = crate::clock::blocking(move |b| eitri::fs::symlink_metadata(b, &at))
            .await
            .map_err(io::Error::other)??;
        let mut tasks = JoinSet::new();
        tasks.spawn(record(rx, sid.to_string(), writer));
        Ok(SessionNet {
            provider,
            socket,
            bound: (m.dev(), m.ino()),
            tasks,
            web: None,
            broker: None,
            held: None,
            guard: None,
            view: None,
            ended: false,
        })
    }

    /// The network's end: the listeners and the tasks stop, the broker closes, and the sockets that
    /// are still this one's are removed on a blocking thread (never on a runtime worker).
    pub async fn end(mut self) {
        if let Some(guard) = self.guard.take() {
            guard.end().await;
        }
        if let Some(view) = self.view.take() {
            view.end().await;
        }
        let files = self.close();
        annall::done(
            crate::clock::blocking(move |b| remove_ours(b, &files)).await,
            "the session network's sockets",
        );
    }

    /// What the end and an unwinding drop share: everything closed, and the sockets to remove (with their (dev, inode)).
    fn close(&mut self) -> Vec<(PathBuf, (u64, u64))> {
        self.ended = true;
        self.provider.shutdown();
        self.tasks.abort_all();
        let mut files = vec![(self.socket.clone(), self.bound)];
        if let Some(mut web) = self.web.take() {
            files.push(web.close());
        }
        if let Some((broker, cdp, bound)) = self.broker.take() {
            broker.close();
            files.push((cdp, bound));
        }
        files
    }

    /// The socket the session's relay reaches.
    pub fn socket(&self) -> &Path {
        &self.socket
    }

    /// The project's private view, which goes with the session from now on.
    pub(crate) fn set_view(&mut self, view: crate::view_server::ViewServer) {
        self.view = Some(view);
    }

    /// The session's keyring guard, which goes with the session from now on.
    pub(crate) fn set_guard(&mut self, guard: crate::agy_guard::Guard) {
        self.guard = Some(guard);
    }

    pub(crate) fn guard(&mut self) -> Option<&mut crate::agy_guard::Guard> {
        self.guard.as_mut()
    }

    /// The session's web proxy, which goes with the session from now on.
    pub fn set_web(&mut self, web: crate::web::WebProxy) {
        self.web = Some(web);
    }
}

impl Drop for SessionNet {
    /// Only a report: an ended network has nothing left. On a panic's unwinding it cleans up as the end would (the
    /// one place a drop may); otherwise an unended network is its owner's bug.
    fn drop(&mut self) {
        if self.ended {
            return;
        }
        if std::thread::panicking() {
            let files = self.close();
            saman::unwinding(|b| remove_ours(b, &files));
            return;
        }
        panic!(
            "the network of the session on {} was dropped without its end (SessionNet::end)",
            self.socket.display()
        );
    }
}

/// Each socket of FILES that is still the one bound there (its (dev, inode)) removed: never a later session's on the
/// same path. Blocking: a blocking thread's.
pub(crate) fn remove_ours(b: &saman::Blocking, files: &[(PathBuf, (u64, u64))]) {
    for (p, bound) in files {
        if eitri::fs::symlink_metadata(b, p).is_ok_and(|m| (m.dev(), m.ino()) == *bound) {
            annall::done(eitri::fs::remove_file(b, p), "std::fs::remove_file");
        }
    }
}

/// A provider proxy on `DIR/proxy.sock` (a stale file removed first, then 0600; the dir is the session's, 0700),
/// allowing ALLOW with PINNED resolved to fixed addresses; what it refuses goes to EVENTS.  The caller removes the
/// socket ([`SessionNet`] does).
pub async fn bind_provider(
    dir: &Path,
    allow: Vec<Target>,
    pinned: Vec<(String, IpAddr)>,
    events: mpsc::Sender<ProxyEvent>,
) -> io::Result<ProxyHandle> {
    let listener =
        stofn::socket::bind_socket_async(&dir.join(runstav::paths::SESSION_PROXY_SOCKET)).await?;
    let handle = proxy::start(
        proxy::ProxyConfig {
            allow,
            pinned,
            ..Default::default()
        },
        std::sync::Arc::new(proxy::SystemResolver),
        events,
    );
    handle.listen(proxy::Listener::Unix(listener), 1);
    Ok(handle)
}

/// NAME's file in the first folder of PATH (a `PATH` value) that has it, as the shell would find it; none: not there.
pub fn on_path(
    b: &saman::Blocking,
    path: Option<std::ffi::OsString>,
    name: &str,
) -> Option<PathBuf> {
    std::env::split_paths(&path?)
        .map(|d| d.join(name))
        .find(|p| p.is_absolute() && eitri::fs::is_file(b, p))
}

/// The proxy's events for session SID: a denied host as a store event (the proxy says each once per target), and a
/// refusal (a private address, a malformed request) in the log only.
async fn record(mut rx: mpsc::Receiver<ProxyEvent>, sid: String, writer: Option<Writer>) {
    while let Some(ev) = rx.recv().await {
        match ev {
            ProxyEvent::Denied { target, .. } => {
                let host = target.to_string();
                tracing::info!(sid = %sid, host = %host, "the provider proxy denied a host not on its allowlist");
                if let Some(w) = &writer {
                    denied_event(w, &sid, host).await;
                }
            }
            ProxyEvent::Refused { target, why, .. } => {
                tracing::info!(sid = %sid, request = %target, ?why, "the provider proxy refused a request");
            }
            // The web policy's events; this proxy runs the allowlist policy, which never sends them.
            _ => {}
        }
    }
}

/// The `proxy-denied` event: kind `status`, the session as its agent, data `{"proxy-denied": true, session, host}`.
async fn denied_event(w: &Writer, sid: &str, host: String) {
    use norn::write::event::{Event, EventKind, event};
    let sid = sid.to_string();
    let caller = crate::runner::service();
    let r = w
        .write(&caller, "agents/proxy-denied", move |tx| {
            event(
                tx,
                Event {
                    at: crate::clock::wall_secs(),
                    agent: Some(sid.clone()),
                    job: None,
                    task: None,
                    kind: EventKind::Status,
                    summary: format!(
                        "the provider proxy denied {host}: not on the session's allowlist"
                    ),
                    data: Some(
                        serde_json::json!({"proxy-denied": true, "session": sid, "host": host}),
                    ),
                    turn: false,
                },
            )
            .map(|_| ())
        })
        .await;
    if let Err(e) = r {
        tracing::debug!("the proxy-denied event was not written: {e:?}");
    }
}

// the names the provider proxy pins: in `stjorn` (a plugin's proxy reads them too)
pub use stjorn::pins::pins;

#[cfg(test)]
mod tests;
