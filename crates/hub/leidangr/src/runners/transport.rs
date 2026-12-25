//! How the hub reaches a runner (docs/develop/hub.md, "Runners: the transport").
//!
//! [`Transport`] opens a runner's three sessions (control, bulk in, bulk out), checks the link with a real round trip,
//! replaces a master that fails it and stops one. [`OpensshTransport`] drives the user's own OpenSSH: one master per
//! runner through the `openssh` crate's native mux, with the generated config of [`super::ssh_config`] and strict host
//! keys. The hub never sends `-O exit`: a master is replaced or stopped by stopping its listener (`-O stop`), so
//! sessions on it finish or end through the keep-alive.
//!
//! A lost link is never a job's result: nothing here reads an ssh exit status as anything about a job. ssh's error
//! output is classified ([`classify_stderr`]): a login the user must do at a terminal (Tailscale's additional check,
//! a key's passphrase, a host key not known yet) is [`LinkError::NeedsLogin`]; a changed host key is
//! [`LinkError::HostKeyChanged`] and is never accepted.

use super::RunnerCfg;
use super::hostkey::{HostKeys, UserFile};
use mimir::BoxFuture;
#[cfg(all(unix, not(target_os = "android")))]
use std::path::Path;
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite};

/// The sessions one runner gets: control, bulk in, bulk out.
pub const SESSIONS: u32 = 3;

/// How long a round trip may take before the link counts as lost: what the keep-alive allows
/// (`ServerAliveInterval 15` × `ServerAliveCountMax 4`).
pub const ROUND_TRIP_DEADLINE: Duration = Duration::from_secs(60);

/// What the user must do at a terminal before the hub can reach a runner. The hub shows it on a card ("Log in to
/// desktop: run `ssh desktop true` in a terminal") and does nothing else: it never opens a URL or answers a prompt.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Login {
    /// The host wants a fresh login the user does in a browser (an SSO check, a device code, an overlay's check; the
    /// Tailscale SSH one is a single example); the URL it printed, if any, is shown and never opened.
    Interactive { url: Option<String> },
    /// A key wants its passphrase (`BatchMode` never asks).
    Passphrase,
    /// The host's key is not known yet: the user checks and accepts it once in a terminal.
    UnknownHostKey,
    /// The host's key differs from the known one. Never accepted by the hub; [`link_error`] makes it
    /// [`LinkError::HostKeyChanged`].
    HostKeyChanged,
}

impl Login {
    /// The command the card asks the user to run for HOST.
    pub fn command(&self, host: &str) -> String {
        format!("ssh {host} true")
    }
}

/// Why a runner can't be reached. None of these is ever a job's result.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkError {
    /// The link is down, or didn't answer within [`ROUND_TRIP_DEADLINE`]: redial with [`Redial::delay`].
    Lost,
    /// The user must log in first; no redial until they have.
    NeedsLogin(Login),
    /// The runner's host key changed. Never accepted automatically. The fingerprint of the key it presents now, when
    /// ssh printed it.
    HostKeyChanged(Option<String>),
    /// The host key of a runner the user pinned at `add` changed: the pinned fingerprints and the one presented now
    /// (when ssh printed it). Nothing re-pins by itself: the user removes the runner and adds it again with the new
    /// fingerprint.
    PinChanged {
        old: Vec<String>,
        new: Option<String>,
    },
    /// The key of a jump host on the way to a pinned runner is unknown or changed (CHANGED). Its own `known_hosts` is the
    /// user's, so the user checks it with `ssh HOST true`; nothing of the runner is pinned or changed.
    JumpHostKey { host: String, changed: bool },
    /// A host key check failed for HOST, which ssh named: the runner or a jump host. [`for_runner`] knows which and
    /// turns it into another variant; it never leaves [`open_link`].
    KeyOf {
        host: String,
        changed: bool,
        new: Option<String>,
    },
    /// Refused for a reason that a redial won't change, in ssh's or our own words.
    Refused(String),
}

impl std::fmt::Display for LinkError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LinkError::Lost => f.write_str("the link is lost"),
            LinkError::NeedsLogin(l) => write!(f, "needs a login: {l:?}"),
            LinkError::HostKeyChanged(None) => f.write_str("the runner's host key changed"),
            LinkError::HostKeyChanged(Some(now)) => {
                write!(f, "the runner's host key changed: it presents {now}")
            }
            LinkError::PinChanged { old, new } => write!(
                f,
                "the runner's host key changed: pinned {}, it presents {}; nothing re-pins by itself (remove the runner and add it again with `--pin` of the new fingerprint)",
                old.join(", "),
                new.as_deref().unwrap_or("another key")
            ),
            LinkError::JumpHostKey { host, changed } => write!(
                f,
                "the jump host {host}'s host key is {}, not the runner's; check it yourself with `ssh {host} true`",
                if *changed { "changed" } else { "unknown" }
            ),
            LinkError::KeyOf { host, changed, .. } => write!(
                f,
                "the host key of {host} is {}",
                if *changed { "changed" } else { "unknown" }
            ),
            LinkError::Refused(why) => write!(f, "refused: {why}"),
        }
    }
}

impl std::error::Error for LinkError {}

/// Whether the host's text STDERR asks the user for a login to do in a browser, in any tool's words: a page address and a
/// phrase of authentication (`authenticat…`, `log in`, `login`, `sign in`), and none of ssh's own failures (a refused key
/// or connection may print a help URL). The banner of Tailscale SSH ("requires an additional check") is one example, kept
/// as one phrase beside the others.
fn asks_for_a_login(stderr: &str) -> bool {
    const SSH_FAILED: [&str; 4] = [
        "Permission denied",
        "Connection refused",
        "Connection closed",
        "Connection timed out",
    ];
    const PHRASES: [&str; 6] = [
        "authenticat",
        "log in",
        "login",
        "sign in",
        "additional check",
        "verify your identity",
    ];
    if SSH_FAILED.iter().any(|f| stderr.contains(f)) {
        return false;
    }
    let lower = stderr.to_lowercase();
    // the check's text without its URL is still a login (a banner printed in two lines, the second lost)
    lower.contains("additional check")
        || (lower.contains("https://") && PHRASES.iter().any(|p| lower.contains(p)))
}

/// The login ssh's error output STDERR asks for, if any.
pub fn classify_stderr(stderr: &str) -> Option<Login> {
    if stderr.contains("REMOTE HOST IDENTIFICATION HAS CHANGED")
        || stderr.contains("has changed and you have requested strict checking")
    {
        return Some(Login::HostKeyChanged);
    }
    if asks_for_a_login(stderr) {
        let url = stderr
            .split_whitespace()
            .find_map(|w| w.find("https://").map(|at| &w[at..]))
            .map(|w| w.trim_end_matches(['.', ',', ')', '"', '\'']).to_string());
        return Some(Login::Interactive { url });
    }
    if stderr.contains("passphrase") {
        return Some(Login::Passphrase);
    }
    if stderr.contains("host key is known for") || stderr.contains("Host key verification failed") {
        return Some(Login::UnknownHostKey);
    }
    None
}

/// What ssh says when the machine is down or out of reach: a lost link, redialed.
const LOST: [&str; 12] = [
    "Connection refused",
    "Connection timed out",
    "Operation timed out",
    "No route to host",
    "Network is unreachable",
    "Connection reset",
    "Connection closed",
    "closed by remote host",
    "Broken pipe",
    "Could not resolve hostname",
    "Temporary failure in name resolution",
    "kex_exchange_identification",
];

/// ssh's error output STDERR as a [`LinkError`]: a login, a changed host key, a lost link (the machine down or
/// unreachable), or a refusal in ssh's words.
pub fn link_error(stderr: &str) -> LinkError {
    match classify_stderr(stderr) {
        Some(Login::HostKeyChanged) => {
            LinkError::HostKeyChanged(super::hostkey::presented_in(stderr))
        }
        Some(l) => LinkError::NeedsLogin(l),
        None if LOST.iter().any(|p| stderr.contains(p)) => LinkError::Lost,
        None => LinkError::Refused(stderr.trim().to_string()),
    }
}

/// [`link_error`] for a connect that may run over a jump host: a key failure that names its host is a
/// [`LinkError::KeyOf`], so [`for_runner`] can tell the runner's key from a jump host's.
fn link_error_named(stderr: &str) -> LinkError {
    match (link_error(stderr), super::hostkey::named_host(stderr)) {
        (LinkError::HostKeyChanged(new), Some(host)) => LinkError::KeyOf {
            host,
            changed: true,
            new,
        },
        (LinkError::NeedsLogin(Login::UnknownHostKey), Some(host)) => LinkError::KeyOf {
            host,
            changed: false,
            new: None,
        },
        (e, _) => e,
    }
}

/// E as it applies to R. A cloud machine has no login a terminal could do: its host keys are pinned from its console,
/// so a key ssh doesn't know is a changed one, never accepted, and any other login ssh asks for is a refusal.
pub fn for_runner(r: &RunnerCfg, e: LinkError) -> LinkError {
    match (&r.cloud, e) {
        // a pinned SSH runner's own key is filed under its alias, so a key failure that names another host is a hop
        // before it (a jump host), whose key is the user's own business
        (None, LinkError::KeyOf { host, changed, .. })
            if !r.pinned.is_empty() && host != super::ssh_config::alias(&r.name) =>
        {
            LinkError::JumpHostKey { host, changed }
        }
        (_, LinkError::KeyOf { changed, new, .. }) => for_runner(
            r,
            if changed {
                LinkError::HostKeyChanged(new)
            } else {
                LinkError::NeedsLogin(Login::UnknownHostKey)
            },
        ),
        (Some(_), LinkError::NeedsLogin(Login::UnknownHostKey | Login::HostKeyChanged)) => {
            LinkError::HostKeyChanged(None)
        }
        // an SSH runner the user pinned at `add`: its own `known_hosts` holds the keys, so a key it does not hold is a
        // changed one, and the user is told both fingerprints
        (None, LinkError::HostKeyChanged(new)) if !r.pinned.is_empty() => LinkError::PinChanged {
            old: r.pinned.iter().map(|k| k.fingerprint()).collect(),
            new,
        },
        (None, LinkError::NeedsLogin(Login::UnknownHostKey)) if !r.pinned.is_empty() => {
            LinkError::PinChanged {
                old: r.pinned.iter().map(|k| k.fingerprint()).collect(),
                new: None,
            }
        }
        (Some(_), LinkError::NeedsLogin(l)) => {
            LinkError::Refused(format!("a cloud machine asked for a login ({l:?})"))
        }
        (_, e) => e,
    }
}

/// Redial with backoff after a lost link.
pub struct Redial;

impl Redial {
    /// The redial's backoff (the one backoff, `styri::Backoff`), with its old numbers: 5 s, 15 s, 45 s, then every
    /// 120 s, with no end (a runner that is switched off is dialled again when it may be back).
    pub const WAITS: forseti::styri::Backoff = forseti::styri::Backoff::of(5_000, 3, 120_000);

    /// The wait before redial N (0 for the first after the loss). The backoff has no stop, so it always gives one.
    pub fn delay(n: u32) -> Duration {
        Redial::WAITS
            .wait(n)
            .unwrap_or(Duration::from_millis(120_000))
    }
}

/// When a runner that is out of reach is dialled again: [`Redial::delay`] after the loss, then after each dial that
/// did not bring it back; a runner that is back starts over. The clock holds a deadline, never a tick: its owner
/// ([`RedialClock::due_at`]) sleeps once to the earliest one, and an event wakes it sooner (a link lost, the hub's
/// own address changed: [`RedialClock::restart`]).
#[derive(Debug, Default)]
pub struct RedialClock {
    tries: u32,
    due: Option<u64>,
    /// When it was dialled last (none: not since it was in reach).
    last: Option<u64>,
    /// The next dial was asked for by an address change: it is no failed try of the backoff, so it is not counted.
    evented: bool,
}

impl RedialClock {
    /// Whether to dial now (NOW in seconds), given whether the runner is out of reach.
    pub fn tick(&mut self, unreachable: bool, now: u64) -> bool {
        if !unreachable {
            *self = RedialClock::default();
            return false;
        }
        let due = *self
            .due
            .get_or_insert(now + Redial::delay(self.tries).as_secs());
        if now < due {
            return false;
        }
        if !std::mem::take(&mut self.evented) {
            self.tries = self.tries.saturating_add(1);
        }
        self.due = None;
        self.last = Some(now);
        true
    }

    /// The second this clock next wants a dial at: none while the runner is in reach, or before the loss is seen.
    pub fn due_at(&self) -> Option<u64> {
        self.due
    }

    /// The hub's own network changed at NOW (an address came or went): a runner that is out of reach is dialled at once and
    /// its backoff starts over (design §8), but never sooner than [`Redial::delay`] of 0 after its last dial, so a burst of
    /// changes (a container's interface coming up) is no flood of dials.
    pub fn restart(&mut self, now: u64) {
        self.tries = 0;
        self.evented = true;
        let floor = self.last.map_or(0, |at| at + Redial::delay(0).as_secs());
        self.due = Some(now.max(floor));
    }
}

/// What applies to a runner's connection, from `ssh -G` with its generated config: shown at onboarding and in the
/// runner list, so the user sees what reaches the runner.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Effective {
    pub forward_agent: bool,
    /// Each forward as `ssh -G` prints it: `localforward 127.0.0.1:8080 localhost:80`.
    pub forwards: Vec<String>,
    /// The user's `ProxyJump` or `ProxyCommand`, which stay theirs.
    pub proxy: Option<String>,
}

impl Effective {
    /// Reads `ssh -G`'s output.
    pub fn parse(ssh_g: &str) -> Effective {
        let mut e = Effective::default();
        for line in ssh_g.lines() {
            let (k, v) = line.split_once(' ').unwrap_or((line, ""));
            match k {
                "forwardagent" => e.forward_agent = v != "no",
                "localforward" | "remoteforward" | "dynamicforward" => {
                    e.forwards.push(line.to_string())
                }
                "proxyjump" | "proxycommand" if v != "none" && e.proxy.is_none() => {
                    e.proxy = Some(v.to_string())
                }
                _ => {}
            }
        }
        e
    }
}

/// A reader or writer of one session.
pub type Reader = Box<dyn AsyncRead + Send + Unpin>;
pub type Writer = Box<dyn AsyncWrite + Send + Unpin>;

/// One session: what the hub writes to the remote command and what it reads back. Dropping it ends the session.
pub struct Channel {
    pub tx: Writer,
    pub rx: Reader,
    /// What the remote command writes to its stderr (`None` for a channel made with [`Channel::new`]).
    pub err: Option<Reader>,
    /// What keeps the session open: its process on the master and its place in the runner's session budget.
    _hold: Option<Box<dyn std::any::Any + Send>>,
    /// The master's control socket: the processes of the link name it in their command lines, so a lost link can say what
    /// they did ([`super::link::transport_state`]). None for a channel that has no process.
    transport: Option<std::path::PathBuf>,
}

/// What keeps a session open (its process on the master and its place in the runner's session budget): drop it and
/// the session ends.
pub type Hold = Option<Box<dyn std::any::Any + Send>>;

impl Channel {
    /// The channel in pieces: its writer, reader, standard error and what keeps the session open, which the caller
    /// must keep for as long as it uses the others.
    pub fn split(self) -> (Writer, Reader, Option<Reader>, Hold) {
        (self.tx, self.rx, self.err, self._hold)
    }

    /// A channel over any reader and writer: a link test's in-memory pipe, or another transport's.
    pub fn new(tx: Writer, rx: Reader) -> Channel {
        Channel {
            tx,
            rx,
            err: None,
            _hold: None,
            transport: None,
        }
    }

    /// The master's control socket the channel's process runs on, when it has one.
    pub fn transport(&self) -> Option<&std::path::Path> {
        self.transport.as_deref()
    }
}

/// A runner's three sessions.
pub struct Channels {
    pub control: Channel,
    pub bulk_in: Channel,
    pub bulk_out: Channel,
}

/// How the hub reaches runners. Every runner is named by its [`RunnerCfg::name`].
pub trait Transport: Send + Sync {
    /// The owners the transport keeps start in TREE (the hub's stop tree), on the runtime the caller runs in, before
    /// the first `open`. A transport that keeps none has nothing to do.
    fn start(&self, _tree: &saman::tree::Tree) {}
    /// Dials R's master if it has none (or resumes the one a previous hub left), checks the link with a no-op
    /// command, and opens R's three sessions. A second `open` while R's sessions are open is refused.
    fn open<'a>(&'a self, r: &'a RunnerCfg) -> BoxFuture<'a, Result<Channels, LinkError>>;
    /// A real round trip to R, within [`ROUND_TRIP_DEADLINE`]: a no-op command while a session is free, else the
    /// next bytes on R's control channel (both ends ping every 10 s). A master that answers only its local socket
    /// (`-O check`) says nothing about the link and is not enough.
    fn round_trip<'a>(&'a self, r: &'a str) -> BoxFuture<'a, Result<Duration, LinkError>>;
    /// Stops R's master listening (`-O stop`, never `-O exit`: its open sessions finish or end through the
    /// keep-alive) and dials a new one.
    fn replace_master<'a>(&'a self, r: &'a str) -> BoxFuture<'a, Result<(), LinkError>>;
    /// Stops R's master listening and forgets R.
    fn stop<'a>(&'a self, r: &'a str) -> BoxFuture<'a, ()>;
    /// What the user's own `known_hosts` says of R's host, and the keys the host presents when it says nothing (a
    /// probe through the same ssh, so a `ProxyJump` applies). A transport with no host key of its own (a test's)
    /// has nothing to confirm: the default is a known host.
    fn host_keys<'a>(&'a self, _r: &'a RunnerCfg) -> BoxFuture<'a, Result<HostKeys, LinkError>> {
        Box::pin(async {
            Ok(HostKeys {
                user: UserFile::Known,
                presented: Vec::new(),
            })
        })
    }
    /// Why the last `open` of R counted its link as lost ([`LinkError::Lost`]), in ssh's words: for a person's message
    /// only, nothing decides by it. None: the last `open` had no such end, or the transport has no words.
    fn lost_because(&self, _r: &str) -> Option<String> {
        None
    }
}

#[cfg(all(unix, not(target_os = "android")))]
pub use openssh_impl::{OpensshTransport, effective};

#[cfg(all(unix, not(target_os = "android")))]
mod openssh_impl {
    use super::*;
    use crate::clock;
    use crate::runners::ssh_config;
    use openssh::{ControlPersist, KnownHosts, Session, SessionBuilder, Stdio};
    use std::collections::HashMap;
    use std::num::NonZeroUsize;
    use std::path::PathBuf;
    use std::pin::Pin;
    use std::sync::{Arc, Weak};
    use std::task::{Context, Poll};
    use tokio::io::ReadBuf;
    use tokio::sync::{Notify, OwnedSemaphorePermit, Semaphore};

    /// What a lost link says as well, where the job environment has a proxy.
    pub(super) const NO_PROXY_FOR_SSH: &str =
        "ssh does not get the proxy variables: a ProxyCommand must name its proxy itself.";

    /// The prefix of the folder the `openssh` crate makes for a master (its socket `master` and its log `log`).
    const MASTER_DIR_PREFIX: &str = ".ssh-connection";

    /// [`Transport`] over the user's OpenSSH: a master per runner with its control socket in the runner's folder
    /// under `$XDG_RUNTIME_DIR/drgnx-runners/` (or, where that path would be too long for a socket, a short folder
    /// of its own under `/tmp/drgnx-ssh-<uid>`: [`ssh_config::control_dir`]), which a later hub resumes
    /// ([`openssh::Session::resume_mux`]). Dropping it leaves the masters running (`ControlPersist 10m`) for the next
    /// hub.
    pub struct OpensshTransport {
        runtime_dir: PathBuf,
        links: std::sync::Mutex<HashMap<String, Arc<Slot>>>,
        /// The hub's stop tree, given by [`Transport::start`]: each link's owner starts with the link
        /// ([`OpensshTransport::link_for`]), on the runtime of the `open` that makes it, and ends with the tree (or at
        /// the link's `stop`, which asks it to). Before the start, an `open` is refused.
        owners: std::sync::OnceLock<saman::tree::Tree>,
    }

    /// One runner's link and the owner that runs its changes: each of `open`, `round_trip`, `replace_master`, `stop`
    /// and `check_master` is one job of `turns`, so they run one at a time. A job takes the link out of its slot, works
    /// on it, and puts it back; the slot holds it at every other time.
    struct Slot {
        turns: saman::ordered::Ordered,
        link: std::sync::Mutex<Option<Link>>,
        said: Said,
    }

    /// What ssh said when runner NAME's link counted as lost: each one is a line of the hub's log (`info`: a machine that
    /// is off says it at each redial), and the last one of an `open` is kept for a person's message
    /// ([`Transport::lost_because`]).
    #[derive(Clone)]
    pub(super) struct Said {
        name: String,
        last: Arc<std::sync::Mutex<Option<String>>>,
    }

    impl Said {
        pub(super) fn new(name: &str) -> Said {
            Said {
                name: name.into(),
                last: Arc::default(),
            }
        }

        pub(super) fn words(&self) -> Option<String> {
            let said = saman::lock(&self.last).clone()?;
            // the master's start has no call that sets its environment (`docs/guide/runners.md`, "A proxy")
            let proxy = bifrost::upstream::handed_vars()
                .iter()
                .any(|(name, _)| !name.eq_ignore_ascii_case("NO_PROXY"));
            Some(if proxy {
                format!("{said} {NO_PROXY_FOR_SSH}")
            } else {
                said
            })
        }

        /// The link is lost: KIND of error, in WORDS.
        pub(super) fn lost(&self, kind: &str, words: &str) -> LinkError {
            tracing::info!(kind, "runners: {}: ssh lost the link: {words}", self.name);
            *saman::lock(&self.last) = Some(words.to_string());
            LinkError::Lost
        }

        /// E, which ssh's output STDERR was classified as: a lost link is told with the one line of STDERR that says it
        /// (another line may name a key's file).
        fn of_output(&self, stderr: &str, e: LinkError) -> LinkError {
            if e != LinkError::Lost {
                return e;
            }
            let line = stderr
                .lines()
                .find(|l| LOST.iter().any(|p| l.contains(p)))
                .unwrap_or_default();
            self.lost("Connect", line.trim())
        }

        /// The `openssh` crate's error as a link error: a failed connect is classified from ssh's output; a broken mux
        /// connection is a lost link.
        pub(super) fn ssh_error(&self, e: openssh::Error) -> LinkError {
            let kind = match &e {
                openssh::Error::Connect(io) => {
                    let text = io.to_string();
                    return self.of_output(&text, link_error_named(&text));
                }
                openssh::Error::Disconnected => "Disconnected",
                openssh::Error::RemoteProcessTerminated => "RemoteProcessTerminated",
                openssh::Error::SshMux(_) => "SshMux",
                openssh::Error::ChildIo(_) => "ChildIo",
                e => return LinkError::Refused(e.to_string()),
            };
            // the crate's own words name no cause: that is in the errors under it
            let mut words = e.to_string();
            let mut under = std::error::Error::source(&e);
            while let Some(e) = under {
                words = format!("{words}: {e}");
                under = e.source();
            }
            self.lost(kind, &words)
        }
    }

    impl Slot {
        /// F on the link as one turn, after every turn queued before it. F gets the link and gives it back with its
        /// answer. A turn that was queued runs to its end when its caller is dropped; [`LinkError::Lost`] when the owner
        /// has stopped.
        async fn turn<T, Fut>(
            self: &Arc<Slot>,
            f: impl FnOnce(Link) -> Fut + Send + 'static,
        ) -> Result<T, LinkError>
        where
            T: Send + 'static,
            Fut: std::future::Future<Output = (Link, Result<T, LinkError>)> + Send + 'static,
        {
            let slot = self.clone();
            self.turns
                .run(async move {
                    let Some(l) = saman::lock(&slot.link).take() else {
                        return Err(LinkError::Lost);
                    };
                    let (l, out) = f(l).await;
                    *saman::lock(&slot.link) = Some(l);
                    out
                })
                .await
                .map_err(|_| LinkError::Lost)?
        }
    }

    /// One runner's state: its config, its master, its session budget and, while its sessions are open, what the
    /// control channel has heard.
    struct Link {
        said: Said,
        cfg: RunnerCfg,
        master: Option<Master>,
        budget: Arc<Semaphore>,
        heard: Weak<Heard>,
    }

    /// A master: the session that owns it (stopping it stops the master listening), the handle sessions are opened
    /// from (dropping it does nothing), and its folder.
    struct Master {
        owner: Session,
        handle: Arc<Session>,
        folder: PathBuf,
    }

    impl Master {
        fn new(owner: Session) -> Master {
            let ctl: Box<Path> = owner.control_socket().into();
            let folder = ctl.parent().map(Path::to_path_buf).unwrap_or_default();
            Master {
                handle: Arc::new(Session::resume_mux(ctl, None)),
                owner,
                folder,
            }
        }

        /// Stops the master listening (`-O stop`): its open sessions finish, then it exits. Never `-O exit`.
        async fn stop_listening(self) {
            let Master { owner, folder, .. } = self;
            if let Err(e) = owner.close().await {
                tracing::debug!(error = %e, "runners: stopping a master that had gone");
            }
            match crate::disk::remove_tree(&folder).await {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => {
                    tracing::warn!(folder = %folder.display(), error = %e, "runners: a master's folder stays")
                }
            }
        }
    }

    /// Wakes a round trip waiting on the control channel when bytes arrive on it.
    #[derive(Default)]
    struct Heard {
        notify: Notify,
    }

    /// The control channel's reader, which tells [`Heard`] about every read that brought bytes.
    struct Tapped {
        inner: openssh::ChildStdout,
        heard: Arc<Heard>,
    }

    impl AsyncRead for Tapped {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let before = buf.filled().len();
            let r = Pin::new(&mut self.inner).poll_read(cx, buf);
            if matches!(r, Poll::Ready(Ok(()))) && buf.filled().len() > before {
                self.heard.notify.notify_waiters();
            }
            r
        }
    }

    impl OpensshTransport {
        /// A transport whose runner folders live in RUNTIME_DIR (the hub's `$XDG_RUNTIME_DIR`).
        pub fn new(runtime_dir: impl Into<PathBuf>) -> OpensshTransport {
            OpensshTransport {
                runtime_dir: runtime_dir.into(),
                links: std::sync::Mutex::new(HashMap::new()),
                owners: std::sync::OnceLock::new(),
            }
        }

        /// A transport for the fleet's rows, which use it with no registry: its links' owners start in a strict tree the
        /// transport keeps; the transport's drop asks them to end (a tree dropped with owners that were asked is no leak).
        #[cfg(feature = "test-support")]
        pub fn for_fleet_row(runtime_dir: impl Into<PathBuf>) -> OpensshTransport {
            let t = OpensshTransport::new(runtime_dir);
            let tree = saman::tree::Tree::strict("fleet-row-links", saman::tree::Mode::Together);
            Transport::start(&t, &tree);
            t
        }

        /// The master's local socket answers (`-O check`). Says nothing about the link: a master whose link died
        /// still answers it.
        pub async fn check_master(&self, r: &str) -> Result<(), LinkError> {
            let link = self.link(r).ok_or(LinkError::Lost)?;
            let handle = link
                .turn(|l| async move {
                    let handle = match &l.master {
                        Some(m) => Ok(m.handle.clone()),
                        None => Err(LinkError::Lost),
                    };
                    (l, handle)
                })
                .await?;
            handle.check().await.map_err(|e| link.said.ssh_error(e))
        }

        fn link(&self, name: &str) -> Option<Arc<Slot>> {
            saman::lock(&self.links).get(name).cloned()
        }

        fn link_for(&self, r: &RunnerCfg) -> Result<Arc<Slot>, LinkError> {
            let Some(owners) = self.owners.get() else {
                return Err(LinkError::Refused(
                    "the transport has not started: its owners of links are not running".into(),
                ));
            };
            Ok(saman::lock(&self.links)
                .entry(r.name.clone())
                .or_insert_with(|| {
                    let turns = saman::ordered::Ordered::new("runners-link");
                    // the owner of the link's changes starts with the link, before its first change
                    turns.start(owners);
                    let said = Said::new(&r.name);
                    Arc::new(Slot {
                        turns,
                        said: said.clone(),
                        link: std::sync::Mutex::new(Some(Link {
                            said,
                            cfg: r.clone(),
                            master: None,
                            budget: Arc::new(Semaphore::new(SESSIONS as usize)),
                            heard: Weak::new(),
                        })),
                    })
                })
                .clone())
        }
    }

    /// L's master: the one it has if its socket answers, else the one a previous hub left, else a new one. The masters'
    /// sockets are in folders of RUNTIME_DIR.
    async fn master(runtime_dir: &Path, l: &mut Link) -> Result<Arc<Session>, LinkError> {
        if let Some(m) = &l.master {
            if m.handle.check().await.is_ok() {
                return Ok(m.handle.clone());
            }
            if let Some(m) = l.master.take() {
                m.stop_listening().await;
            }
        }
        let dir = control_dir_async(runtime_dir, &l.cfg.name)
            .await
            .map_err(|e| {
                LinkError::Refused(format!("{}'s master socket folder: {e}", l.cfg.name))
            })?;
        let m = match resume(&dir).await {
            Some(m) => m,
            None => {
                let config = ssh_config::path(runtime_dir, &l.cfg.name);
                Master::new(dial(&config, &dir, &l.cfg.host, &l.said).await?)
            }
        };
        let handle = m.handle.clone();
        l.master = Some(m);
        Ok(handle)
    }

    impl Drop for OpensshTransport {
        /// The masters stay for the next hub (`ControlPersist 10m`): each is detached, never stopped.
        fn drop(&mut self) {
            let links = std::mem::take(self.links.get_mut().unwrap_or_else(|e| e.into_inner()));
            for (_, link) in links {
                // the link's owner ends with the transport: the turn that runs finishes, no other starts
                link.turns.stop();
                // a link that a turn works on now is not in its slot: that turn ends with the hub
                if let Some(l) = saman::lock(&link.link).as_mut()
                    && let Some(m) = l.master.take()
                {
                    m.owner.detach();
                }
            }
        }
    }

    /// [`ssh_config::control_dir`], run on the `FS` class.
    async fn control_dir_async(runtime_dir: &Path, name: &str) -> std::io::Result<PathBuf> {
        let (runtime_dir, name) = (runtime_dir.to_path_buf(), name.to_string());
        saman::blocking::FS
            .run("leidangr-control-dir", move |b| {
                ssh_config::control_dir(b, &runtime_dir, &name)
            })
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?
    }

    /// A master a previous hub left in DIR whose socket still answers. The folders of masters that have gone are
    /// removed; a second live one is stopped.
    async fn resume(dir: &Path) -> Option<Master> {
        let entries = crate::disk::folders(dir).await.ok()?;
        let mut found = None;
        for (folder, name, is_dir) in entries {
            if !(name.starts_with(MASTER_DIR_PREFIX) && is_dir) {
                continue;
            }
            let owner = Session::resume_mux(
                folder.join("master").into_boxed_path(),
                Some(folder.join("log").into_boxed_path()),
            );
            let alive = owner.check().await.is_ok();
            let m = Master {
                handle: Arc::new(Session::resume_mux(owner.control_socket().into(), None)),
                owner,
                folder,
            };
            if alive && found.is_none() {
                found = Some(m);
            } else {
                m.stop_listening().await;
            }
        }
        found
    }

    /// How long a dial may take before the link counts as lost. `ConnectTimeout` bounds only the TCP connect: an ssh
    /// that waits for a login, or for a server that never answers, would hold the dial forever.
    const DIAL_BOUND: Duration = Duration::from_secs(45);

    /// The login or host-key failure the logs of the masters being dialled in DIR show, if any: what ssh printed to
    /// its `-E` file while the dial has not ended.
    fn waiting_on_login(b: &saman::Blocking, dir: &Path) -> Option<LinkError> {
        for e in eitri::fs::read_dir(b, dir).ok()?.flatten() {
            if !e
                .file_name()
                .to_string_lossy()
                .starts_with(MASTER_DIR_PREFIX)
            {
                continue;
            }
            let Ok(log) = eitri::fs::read_to_string(b, e.path().join("log")) else {
                continue;
            };
            match classify_stderr(&log) {
                Some(Login::HostKeyChanged) => {
                    return Some(LinkError::HostKeyChanged(
                        super::super::hostkey::presented_in(&log),
                    ));
                }
                Some(l) => return Some(LinkError::NeedsLogin(l)),
                None => {}
            }
        }
        None
    }

    /// A new master for HOST under CONFIG with its socket in DIR ([`await_dial`]).
    async fn dial(
        config: &Path,
        dir: &Path,
        host: &str,
        said: &Said,
    ) -> Result<Session, LinkError> {
        let b = builder(config, dir);
        await_dial(b.connect_mux(host), dir, DIAL_BOUND, said).await
    }

    /// CONNECT, the dial of a master in DIR, to its end. An ssh that prints a login (Tailscale's additional check, a
    /// passphrase) and then waits ends the dial as `needs login` at once, with the text it printed: no retry, no local
    /// fallback, and the hub never opens the URL or answers the prompt. The masters' `-E` logs in DIR are watched (a
    /// subscriber of eitri's one inotify): each change is the event on which the logs are read again, never a poll. A
    /// dial past BOUND is a lost link (its logs are read once more then). With no watch (the user's inotify limit) the
    /// logs are read at the start and at the bound.
    pub(super) async fn await_dial<T>(
        connect: impl std::future::Future<Output = Result<T, openssh::Error>>,
        dir: &Path,
        bound: Duration,
        said: &Said,
    ) -> Result<T, LinkError> {
        let (tx, mut heard) = tokio::sync::mpsc::unbounded_channel::<()>();
        let watch = eitri::watch::watch_with(
            eitri::watch::Spec {
                path: dir.to_owned(),
                kinds: eitri::watch::Kinds::CHANGES | eitri::watch::Kinds::CLOSE_WRITE,
                recursive: true,
            },
            move |_| {
                if tx.send(()).is_err() {
                    tracing::trace!("runners: a dial's log watch outlived its dial");
                }
            },
        );
        if let Err(e) = &watch {
            tracing::debug!(
                "runners: a dial's logs are not watched ({}): read at the bound",
                e.message()
            );
        }
        let read = || {
            let d = dir.to_owned();
            async move {
                clock::blocking(move |b| waiting_on_login(b, &d))
                    .await
                    .ok()
                    .flatten()
            }
        };
        let login = async {
            loop {
                if let Some(e) = read().await {
                    return e;
                }
                if heard.recv().await.is_none() {
                    // no watch: no event comes; the bound ends the dial
                    std::future::pending::<()>().await;
                }
            }
        };
        let raced = async {
            tokio::select! {
                r = connect => r.map_err(|e| said.ssh_error(e)),
                e = login => Err(e),
            }
        };
        // timer: deadline — BOUND: an ssh that waits for a login it never printed, or a server that never answers, sends
        // no event
        let out = match clock::timeout(bound, raced).await {
            Ok(r) => r,
            Err(_) => Err(match read().await {
                Some(login) => login,
                None => said.lost("Deadline", "the dial did not end in time"),
            }),
        };
        drop(watch);
        out
    }

    /// `true` on HANDLE's master within [`ROUND_TRIP_DEADLINE`]: a real trip to the runner and back.
    async fn noop(handle: &Arc<Session>, said: &Said) -> Result<Duration, LinkError> {
        let start = clock::real_now();
        let mut cmd = Session::to_command(handle.clone(), "true");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let out = clock::timeout(ROUND_TRIP_DEADLINE, cmd.output())
            .await
            .map_err(|_| said.lost("Deadline", "`true` had no answer in time"))?
            .map_err(|e| said.ssh_error(e))?;
        if out.status.success() {
            return Ok(start.elapsed());
        }
        let stderr = String::from_utf8_lossy(&out.stderr);
        Err(match said.of_output(&stderr, link_error_named(&stderr)) {
            // a failed `true` that ssh says nothing about is the runner's shell refusing us
            LinkError::Refused(s) if s.is_empty() => {
                LinkError::Refused(format!("`true` exited with {}", out.status))
            }
            e => e,
        })
    }

    /// One session on HANDLE's master running ARGV, holding PERMIT until it is dropped. HEARD taps its stdout.
    async fn session(
        handle: &Arc<Session>,
        argv: &[String],
        heard: Option<Arc<Heard>>,
        permit: OwnedSemaphorePermit,
        said: &Said,
    ) -> Result<Channel, LinkError> {
        let mut cmd = Session::to_command(handle.clone(), argv[0].as_str());
        cmd.args(&argv[1..])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = cmd.spawn().await.map_err(|e| said.ssh_error(e))?;
        let lost = || LinkError::Refused("a session came without its pipes".into());
        let tx = child.stdin().take().ok_or_else(lost)?;
        let rx = child.stdout().take().ok_or_else(lost)?;
        let err = child.stderr().take().ok_or_else(lost)?;
        let rx: Reader = match heard {
            Some(heard) => Box::new(Tapped { inner: rx, heard }),
            None => Box::new(rx),
        };
        Ok(Channel {
            tx: Box::new(tx),
            rx,
            err: Some(Box::new(err)),
            _hold: Some(Box::new((child, permit))),
            transport: Some(handle.control_socket().to_path_buf()),
        })
    }

    impl Transport for OpensshTransport {
        fn start(&self, tree: &saman::tree::Tree) {
            // once: a second start keeps the first tree
            annall::done(
                self.owners.set(tree.clone()).map_err(|_| "set"),
                "the transport's tree",
            );
        }

        fn open<'a>(&'a self, r: &'a RunnerCfg) -> BoxFuture<'a, Result<Channels, LinkError>> {
            Box::pin(async move {
                r.check()
                    .map_err(|e| LinkError::Refused(e.message().to_owned()))?;
                let link = self.link_for(r)?;
                // what an earlier open said is not this one's
                *saman::lock(&link.said.last) = None;
                let (runtime_dir, cfg) = (self.runtime_dir.clone(), r.clone());
                link.turn(move |mut l| async move {
                    let out = open_link(&runtime_dir, &cfg, &mut l).await;
                    (l, out)
                })
                .await
            })
        }

        fn round_trip<'a>(&'a self, r: &'a str) -> BoxFuture<'a, Result<Duration, LinkError>> {
            Box::pin(async move {
                let link = self.link(r).ok_or(LinkError::Lost)?;
                let runtime_dir = self.runtime_dir.clone();
                let (handle, permit, heard) = link
                    .turn(move |mut l| async move {
                        let out = match master(&runtime_dir, &mut l).await {
                            Ok(handle) => {
                                let permit = l.budget.clone().try_acquire_owned().ok();
                                Ok((handle, permit, l.heard.upgrade()))
                            }
                            Err(e) => Err(e),
                        };
                        (l, out)
                    })
                    .await?;
                match (permit, heard) {
                    (Some(_permit), _) => noop(&handle, &link.said).await,
                    (None, Some(heard)) => {
                        let start = clock::real_now();
                        clock::timeout(ROUND_TRIP_DEADLINE, heard.notify.notified())
                            .await
                            .map_err(|_| LinkError::Lost)?;
                        Ok(start.elapsed())
                    }
                    (None, None) => Err(LinkError::Refused(format!(
                        "{r}'s sessions are all taken and none is a control channel"
                    ))),
                }
            })
        }

        fn replace_master<'a>(&'a self, r: &'a str) -> BoxFuture<'a, Result<(), LinkError>> {
            Box::pin(async move {
                let link = self.link(r).ok_or(LinkError::Lost)?;
                let (runtime_dir, name) = (self.runtime_dir.clone(), r.to_string());
                link.turn(move |mut l| async move {
                    let out = replace_link_master(&runtime_dir, &name, &mut l).await;
                    (l, out)
                })
                .await
            })
        }

        fn host_keys<'a>(&'a self, r: &'a RunnerCfg) -> BoxFuture<'a, Result<HostKeys, LinkError>> {
            Box::pin(async move { probe_keys(&self.runtime_dir, r).await })
        }

        fn lost_because(&self, r: &str) -> Option<String> {
            self.link(r)?.said.words()
        }

        fn stop<'a>(&'a self, r: &'a str) -> BoxFuture<'a, ()> {
            Box::pin(async move {
                let link = saman::lock(&self.links).remove(r);
                let master = match link {
                    Some(link) => {
                        let master = link
                            .turn(|mut l| async move {
                                let master = l.master.take();
                                (l, Ok(master))
                            })
                            .await
                            .unwrap_or(None);
                        // the slot left the table: nothing asks its owner again, so the owner ends with the link
                        link.turns.stop();
                        master
                    }
                    None => None,
                };
                if let Some(m) = master {
                    m.stop_listening().await;
                }
            })
        }
    }

    /// The channels of runner CFG's link L: its budget taken, its ssh config written, its master reached, the three
    /// sessions started. One turn of the link ([`Slot::turn`]).
    async fn open_link(
        runtime_dir: &Path,
        r: &RunnerCfg,
        l: &mut Link,
    ) -> Result<Channels, LinkError> {
        let mut permits = l
            .budget
            .clone()
            .try_acquire_many_owned(SESSIONS)
            .map_err(|_| LinkError::Refused(format!("{}'s sessions are open already", r.name)))?;
        l.cfg = r.clone();
        if r.cloud.is_none() && !r.pinned.is_empty() {
            // the runner's pinned keys, rendered from its record: an output of it, never read back
            let (dir, name, text) = (
                runtime_dir.to_path_buf(),
                r.name.clone(),
                ssh_config::known_hosts_text(r),
            );
            clock::blocking(move |b| {
                ssh_config::write_in(b, &dir, &name, ssh_config::KNOWN_HOSTS, &text)
            })
            .await
            .map_err(|e| e.to_string())
            .and_then(|w| w.map_err(|e| e.to_string()))
            .map_err(|e| LinkError::Refused(format!("writing {}'s known_hosts: {e}", r.name)))?;
        }
        let (dir, name, text) = (
            runtime_dir.to_path_buf(),
            r.name.clone(),
            ssh_config::render(r, &ssh_config::dir(runtime_dir, &r.name)),
        );
        clock::blocking(move |b| ssh_config::write(b, &dir, &name, &text))
            .await
            .map_err(|e| e.to_string())
            .and_then(|w| w.map_err(|e| e.to_string()))
            .map_err(|e| LinkError::Refused(format!("writing {}'s ssh config: {e}", r.name)))?;
        let handle = master(runtime_dir, l).await.map_err(|e| for_runner(r, e))?;
        // the link answers, and no login stands in the way, before any session of ours starts
        noop(&handle, &l.said).await.map_err(|e| for_runner(r, e))?;
        let heard = Arc::new(Heard::default());
        let (p1, p2) = (permits.split(1), permits.split(1));
        let (Some(p1), Some(p2)) = (p1, p2) else {
            unreachable!("three permits were taken")
        };
        let (said, argv) = (&l.said, &r.remote);
        let control = session(&handle, &argv.control, Some(heard.clone()), p1, said).await?;
        let bulk_in = session(&handle, &argv.bulk_in, None, p2, said).await?;
        let bulk_out = session(&handle, &argv.bulk_out, None, permits, said).await?;
        l.heard = Arc::downgrade(&heard);
        Ok(Channels {
            control,
            bulk_in,
            bulk_out,
        })
    }

    /// Link L's master stopped listening and a new one dialled. One turn of the link ([`Slot::turn`]).
    async fn replace_link_master(
        runtime_dir: &Path,
        r: &str,
        l: &mut Link,
    ) -> Result<(), LinkError> {
        if let Some(m) = l.master.take() {
            m.stop_listening().await;
        }
        let dir = control_dir_async(runtime_dir, r)
            .await
            .map_err(|e| LinkError::Refused(format!("{r}'s master socket folder: {e}")))?;
        let config = ssh_config::path(runtime_dir, r);
        let owner = dial(&config, &dir, &l.cfg.host, &l.said)
            .await
            .map_err(|e| for_runner(&l.cfg, e))?;
        l.master = Some(Master::new(owner));
        Ok(())
    }

    /// `ssh -F CONFIG` with EXTRA options (`-o`) running `true` on HOST, batch mode, no master and no multiplexing: whether
    /// it passed, and what it printed on standard error. A host that does not answer within [`DIAL_BOUND`] is a lost link.
    async fn ssh_true(
        config: &Path,
        host: &str,
        extra: &[String],
    ) -> Result<(bool, String), LinkError> {
        if host.starts_with('-') {
            return Err(LinkError::Refused(format!(
                "the host {host:?} reads as an option"
            )));
        }
        let mut c = crate::proc::Command::new("ssh");
        c.arg("-F").arg(config);
        for o in [
            "BatchMode=yes",
            "ConnectTimeout=15",
            "ControlMaster=no",
            "ControlPath=none",
            "ControlPersist=no",
        ] {
            c.arg("-o").arg(o);
        }
        for o in extra {
            c.arg("-o").arg(o);
        }
        c.arg(host).arg("true").stdin(Stdio::null());
        let out = clock::timeout(DIAL_BOUND, c.output_async())
            .await
            .map_err(|_| LinkError::Lost)?
            .map_err(|e| LinkError::Refused(format!("ssh: {e}")))?;
        Ok((
            out.status.success(),
            String::from_utf8_lossy(&out.stderr).into_owned(),
        ))
    }

    /// The fingerprints of the keys the user's `known_hosts` holds where ssh named the offending one in STDERR (none when
    /// it did not say, or the line cannot be read).
    async fn known_in(stderr: &str) -> Vec<String> {
        let Some((path, line)) = super::super::hostkey::offending(stderr) else {
            return Vec::new();
        };
        let read = clock::blocking(move |b| eitri::fs::read_to_string(b, &path))
            .await
            .ok()
            .and_then(|r| r.ok());
        read.and_then(|t| {
            t.lines().nth(line.checked_sub(1)?).map(|l| {
                super::super::hostkey::parse(l)
                    .iter()
                    .map(|k| k.fingerprint())
                    .collect()
            })
        })
        .unwrap_or_default()
    }

    /// What the user's `known_hosts` says of R's host, and, for a host it does not know or holds another key for, the
    /// keys the host presents: the same ssh as the runner's link (the user's config, so a `ProxyJump` applies), once
    /// with strict checking against the user's file, and once more that learns what the host presents into a file of the
    /// runner's folder (`StrictHostKeyChecking=accept-new` on the command line, for that one run: the key is written
    /// before the login, so a host that refuses our key still gives it). Nothing is trusted by this: the user confirms.
    async fn probe_keys(runtime_dir: &Path, r: &RunnerCfg) -> Result<HostKeys, LinkError> {
        use super::super::hostkey::parse;
        let mut plain = r.clone();
        plain.pinned.clear();
        let (dir, name, text) = (
            runtime_dir.to_path_buf(),
            r.name.clone(),
            ssh_config::render(&plain, &ssh_config::dir(runtime_dir, &r.name)),
        );
        let config = clock::blocking(move |b| ssh_config::write(b, &dir, &name, &text))
            .await
            .map_err(|e| e.to_string())
            .and_then(|w| w.map_err(|e| e.to_string()))
            .map_err(|e| LinkError::Refused(format!("writing {}'s ssh config: {e}", r.name)))?;
        let (ok, stderr) = ssh_true(&config, &r.host, &[]).await?;
        let user = if ok {
            UserFile::Known
        } else {
            match classify_stderr(&stderr) {
                Some(Login::UnknownHostKey) => UserFile::Unknown,
                Some(Login::HostKeyChanged) => UserFile::Differs {
                    known: known_in(&stderr).await,
                },
                Some(l) => return Err(LinkError::NeedsLogin(l)),
                // the host key is checked before the login: a refused key still means the key is the user's known one
                None if stderr.contains("Permission denied") => UserFile::Known,
                None => return Err(Said::new(&r.name).of_output(&stderr, link_error(&stderr))),
            }
        };
        if user == UserFile::Known {
            return Ok(HostKeys {
                user,
                presented: Vec::new(),
            });
        }
        let (dir, name) = (runtime_dir.to_path_buf(), r.name.clone());
        let learned =
            clock::blocking(move |b| ssh_config::write_in(b, &dir, &name, "learned_hosts", ""))
                .await
                .map_err(|e| e.to_string())
                .and_then(|w| w.map_err(|e| e.to_string()))
                .map_err(|e| {
                    LinkError::Refused(format!("writing {}'s learned keys: {e}", r.name))
                })?;
        // the run may fail at the login: the key is in the file by then, which is all it is for
        ssh_true(
            &config,
            &r.host,
            &[
                "StrictHostKeyChecking=accept-new".to_string(),
                format!("UserKnownHostsFile={}", learned.display()),
                "GlobalKnownHostsFile=none".to_string(),
            ],
        )
        .await?;
        let text = clock::blocking(move |b| eitri::fs::read_to_string(b, &learned))
            .await
            .ok()
            .and_then(|r| r.ok())
            .unwrap_or_default();
        Ok(HostKeys {
            user,
            presented: parse(&text),
        })
    }

    /// What applies to HOST's connection under the generated CONFIG: `ssh -G -F CONFIG HOST`, which reads the configs
    /// and connects nowhere.
    pub async fn effective(config: &Path, host: &str) -> Result<Effective, LinkError> {
        if host.starts_with('-') {
            return Err(LinkError::Refused(format!(
                "the host {host:?} reads as an option"
            )));
        }
        let out = crate::proc::Command::new("ssh")
            .arg("-G")
            .arg("-F")
            .arg(config)
            .arg(host)
            .stdin(std::process::Stdio::null())
            .output_async()
            .await
            .map_err(|e| LinkError::Refused(format!("ssh -G: {e}")))?;
        if !out.status.success() {
            return Err(LinkError::Refused(format!(
                "ssh -G: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(Effective::parse(&String::from_utf8_lossy(&out.stdout)))
    }

    /// The master's builder with its generated CONFIG and its socket in CONTROL_DIR: strict host keys and the
    /// design's persistence on its command line as well (the crate's defaults, accept-new and forever, would win
    /// over the file there).
    pub(super) fn builder(config: &Path, control_dir: &Path) -> SessionBuilder {
        let mut b = SessionBuilder::default();
        b.config_file(config)
            .known_hosts_check(KnownHosts::Strict)
            .control_directory(control_dir)
            .control_persist(ControlPersist::IdleFor(
                NonZeroUsize::new(600).expect("600 is not zero"),
            ));
        b
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TAILSCALE: &str = "# Tailscale SSH requires an additional check.\n\
                             # To authenticate, visit: https://login.tailscale.com/a/1a2b3c4d5e\n";

    // [D] pure
    #[test]
    fn classify_tailscale_check_is_needs_login_with_url() {
        let want = Login::Interactive {
            url: Some("https://login.tailscale.com/a/1a2b3c4d5e".into()),
        };
        assert_eq!(classify_stderr(TAILSCALE), Some(want.clone()));
        assert_eq!(link_error(TAILSCALE), LinkError::NeedsLogin(want));
        // without a URL it is still a login, never a lost link
        assert_eq!(
            classify_stderr("Tailscale SSH requires an additional check.\n"),
            Some(Login::Interactive { url: None })
        );
        assert_eq!(
            classify_stderr("Enter passphrase for key 'id_ed25519':"),
            Some(Login::Passphrase)
        );
        assert_eq!(
            classify_stderr(
                "No ED25519 host key is known for desktop and you have requested strict checking.\n\
                 Host key verification failed.\n"
            ),
            Some(Login::UnknownHostKey)
        );
        assert_eq!(
            Login::Passphrase.command("desktop"),
            "ssh desktop true".to_string()
        );
        // the machine down is a lost link, a key the runner refuses is a refusal, neither a login
        for down in [
            "ssh: connect to host desktop port 22: Connection refused",
            "ssh: connect to host desktop port 22: Connection timed out",
            "ssh: Could not resolve hostname desktop: Name or service not known",
            "Connection closed by 10.0.0.7 port 22",
        ] {
            assert_eq!(classify_stderr(down), None, "{down}");
            assert_eq!(link_error(down), LinkError::Lost, "{down}");
        }
        let denied = "runner@desktop: Permission denied (publickey).";
        assert_eq!(classify_stderr(denied), None);
        assert_eq!(link_error(denied), LinkError::Refused(denied.into()));
    }

    // [D] pure (the user, 2026-12-14: no tool's own words are assumed): a host that asks for a login in a browser, in any
    // words, is a login with its URL, never a lost link and never a refusal; ssh's own errors and a plain banner are not
    #[test]
    fn any_host_that_asks_for_a_browser_login_is_a_login() {
        for (text, url) in [
            (
                "Please authenticate: visit https://sso.example.invalid/device?code=AB-12CD to continue\n",
                Some("https://sso.example.invalid/device?code=AB-12CD"),
            ),
            (
                "To log in, open https://idp.example.invalid/login/9f8e7d.\n",
                Some("https://idp.example.invalid/login/9f8e7d"),
            ),
            (
                "Authentication required: sign in at (https://auth.example.invalid/x)\n",
                Some("https://auth.example.invalid/x"),
            ),
        ] {
            let want = Login::Interactive {
                url: url.map(String::from),
            };
            assert_eq!(classify_stderr(text), Some(want.clone()), "{text}");
            assert_eq!(link_error(text), LinkError::NeedsLogin(want), "{text}");
        }
        // a URL in a banner that asks nothing of the user is no login, and an ssh error that holds a URL stays itself
        for text in [
            "Welcome to the build host. Docs: https://docs.example.invalid/hosts\n",
            "ssh: connect to host build port 22: Connection refused (see https://help.example.invalid/ssh)\n",
            "runner@build: Permission denied (publickey). Log in guide: https://help.example.invalid/keys\n",
        ] {
            assert_eq!(classify_stderr(text), None, "{text}");
        }
    }

    // [D] pure
    #[test]
    fn a_host_key_change_is_never_accepted() {
        let changed = "@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
                       @    WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!     @\n\
                       @@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@\n\
                       IT IS POSSIBLE THAT SOMEONE IS DOING SOMETHING NASTY!\n\
                       Host key for desktop has changed and you have requested strict checking.\n\
                       Host key verification failed.\n";
        assert_eq!(classify_stderr(changed), Some(Login::HostKeyChanged));
        assert_eq!(link_error(changed), LinkError::HostKeyChanged(None));
        // a cloud machine's keys are pinned: one ssh doesn't know is a changed one, and no login is ever asked for
        let mut cloud = crate::runners::tests::ssh_runner("c1", "runner@10.0.0.9");
        cloud.cloud = Some(crate::runners::CloudSsh {
            identity_agent: "/r/agent.sock".into(),
            identity_file: "/r/id.pub".into(),
            certificate: "/r/id-cert.pub".into(),
            known_hosts: "/r/known_hosts".into(),
        });
        let unknown = LinkError::NeedsLogin(Login::UnknownHostKey);
        assert_eq!(
            for_runner(&cloud, unknown.clone()),
            LinkError::HostKeyChanged(None)
        );
        assert!(matches!(
            for_runner(&cloud, LinkError::NeedsLogin(Login::Passphrase)),
            LinkError::Refused(_)
        ));
        let ssh = crate::runners::tests::ssh_runner("desktop", "desktop");
        assert_eq!(for_runner(&ssh, unknown.clone()), unknown);
        // the file never lets ssh learn or replace a key on its own
        let text = super::super::ssh_config::render(
            &crate::runners::tests::ssh_runner("desktop", "desktop"),
            Path::new("/r"),
        );
        assert!(text.contains("\nStrictHostKeyChecking yes\n"));
        assert!(text.contains("\nUpdateHostKeys no\n"));
        // and the master is started with strict checking on its command line too
        #[cfg(all(unix, not(target_os = "android")))]
        {
            let b = format!(
                "{:?}",
                openssh_impl::builder(Path::new("/r/ssh_config"), Path::new("/r"))
            );
            assert!(b.contains("known_hosts_check: Strict"), "{b}");
            assert!(b.contains("control_persist: IdleFor(600)"), "{b}");
            assert!(b.contains("config_file: Some(\"/r/ssh_config\")"), "{b}");
            assert!(b.contains("control_dir: Some(\"/r\")"), "{b}");
        }
    }

    // [D] pure: a pinned runner whose host presents another key fails with both fingerprints and never re-pins
    #[test]
    fn a_pinned_runners_changed_key_names_the_old_and_the_new_fingerprint() {
        use crate::runners::cloud::ca::pin::HostKey;
        let mut blob = 11u32.to_be_bytes().to_vec();
        blob.extend_from_slice(b"ssh-ed25519");
        blob.extend_from_slice(&[9; 32]);
        let key = HostKey {
            algo: "ssh-ed25519".into(),
            blob,
        };
        let new = "SHA256:abcDEF0123456789abcDEF0123456789abcDEF01234";
        let stderr = format!(
            "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\n\
             The fingerprint for the ED25519 key sent by the remote host is\n{new}.\n\
             Host key verification failed.\n"
        );
        let mut pinned = crate::runners::tests::ssh_runner("desktop", "desktop");
        pinned.pinned = vec![key.clone()];
        let e = for_runner(&pinned, link_error(&stderr));
        assert_eq!(
            e,
            LinkError::PinChanged {
                old: vec![key.fingerprint()],
                new: Some(new.to_string()),
            }
        );
        let text = e.to_string();
        assert!(
            text.contains(&key.fingerprint()) && text.contains(new),
            "{text}"
        );
        // a runner with no pin keeps ssh's own verdict (the user's known_hosts decides), and says what it was shown
        let plain = crate::runners::tests::ssh_runner("desktop", "desktop");
        assert_eq!(
            for_runner(&plain, link_error(&stderr)),
            LinkError::HostKeyChanged(Some(new.to_string()))
        );
    }

    // [D] pure: a key failure that names a jump host is the jump host's, never the runner's, and no pin is called changed
    #[test]
    fn a_jump_hosts_key_failure_names_the_jump_host_and_not_the_runner() {
        use crate::runners::cloud::ca::pin::HostKey;
        let mut blob = 11u32.to_be_bytes().to_vec();
        blob.extend_from_slice(b"ssh-ed25519");
        blob.extend_from_slice(&[9; 32]);
        let mut pinned = crate::runners::tests::ssh_runner("desktop", "desktop");
        pinned.pinned = vec![HostKey {
            algo: "ssh-ed25519".into(),
            blob,
        }];
        let jump_unknown = "No ED25519 host key is known for jump.example and you have requested strict checking.\n\
                            Host key verification failed.\n";
        let jump_changed = "WARNING: REMOTE HOST IDENTIFICATION HAS CHANGED!\n\
                            Host key for jump.example has changed and you have requested strict checking.\n";
        for (text, changed) in [(jump_unknown, false), (jump_changed, true)] {
            let e = for_runner(&pinned, link_error_named(text));
            assert_eq!(
                e,
                LinkError::JumpHostKey {
                    host: "jump.example".into(),
                    changed
                },
                "{text}"
            );
            assert!(e.to_string().contains("jump host jump.example"), "{e}");
        }
        // the runner's own key (filed under its alias) is still the pin's
        let own = format!(
            "Host key for {} has changed and you have requested strict checking.\n",
            crate::runners::ssh_config::alias("desktop")
        );
        assert!(matches!(
            for_runner(&pinned, link_error_named(&own)),
            LinkError::PinChanged { .. }
        ));
    }

    // [D] pure
    #[test]
    fn redial_backoff_is_the_designs() {
        let secs: Vec<u64> = (0..7).map(|n| Redial::delay(n).as_secs()).collect();
        assert_eq!(secs, [5, 15, 45, 120, 120, 120, 120]);
        assert_eq!(Redial::delay(u32::MAX), Duration::from_secs(120));
    }

    // [D] pure
    #[test]
    fn a_lost_runner_is_dialled_again_on_the_backoff_and_a_returned_one_starts_over() {
        let mut c = RedialClock::default();
        assert!(!c.tick(false, 100), "a runner in reach is not dialled");
        assert!(!c.tick(true, 100), "the loss is seen: wait 5 s");
        assert!(!c.tick(true, 104));
        assert!(c.tick(true, 105), "the first redial");
        assert!(!c.tick(true, 106) && !c.tick(true, 119), "then 15 s");
        assert!(c.tick(true, 121), "the second redial");
        assert!(!c.tick(true, 122) && !c.tick(true, 166), "then 45 s");
        assert!(c.tick(true, 167), "the third redial");
        assert!(!c.tick(true, 168) && !c.tick(true, 287), "then every 120 s");
        assert!(c.tick(true, 288), "the fourth redial");
        assert!(!c.tick(false, 500), "back in reach");
        assert!(
            !c.tick(true, 600) && c.tick(true, 605),
            "a new loss starts at 5 s again"
        );
    }

    // [D] pure (design §8, an address change): the clock holds a deadline its owner sleeps to; a change of the hub's own
    // addresses makes the dial due now and starts the backoff over, and the dial it asks for is no failed try
    #[test]
    fn an_address_change_dials_a_lost_runner_at_once_and_starts_the_backoff_over() {
        let mut c = RedialClock::default();
        assert_eq!(c.due_at(), None, "in reach: no deadline");
        assert!(!c.tick(true, 100));
        assert_eq!(
            c.due_at(),
            Some(105),
            "the loss is seen: the first deadline"
        );
        assert!(c.tick(true, 105), "the first redial");
        assert!(!c.tick(true, 106));
        assert!(c.tick(true, 121), "the second redial, after 15 s");
        assert!(!c.tick(true, 122));
        assert_eq!(c.due_at(), Some(167), "the third wait is 45 s");
        c.restart(130);
        assert_eq!(c.due_at(), Some(130), "the address changed: due now");
        assert!(c.tick(true, 130), "dialled at once");
        assert!(!c.tick(true, 131));
        assert_eq!(
            c.due_at(),
            Some(136),
            "the event's dial was no failed try: the wait starts at 5 s again"
        );
    }

    // [D] pure: a burst of address changes is no flood of dials: not sooner than 5 s after the last dial
    #[test]
    fn a_burst_of_address_changes_dials_once_per_five_seconds() {
        let mut c = RedialClock::default();
        assert!(!c.tick(true, 100) && c.tick(true, 105));
        c.restart(106);
        assert_eq!(c.due_at(), Some(110), "5 s after the dial of 105");
        assert!(!c.tick(true, 109) && c.tick(true, 110));
        c.restart(200);
        assert_eq!(c.due_at(), Some(200), "long after the last dial: at once");
        // a runner that came back forgets the change
        assert!(!c.tick(false, 201));
        assert_eq!(c.due_at(), None);
    }

    // [D] pure
    #[test]
    fn effective_reads_ssh_g() {
        let out = "host desktop\nuser runner\nforwardagent no\nclearallforwardings yes\n\
                   localforward 127.0.0.1:8080 localhost:80\nremoteforward [::1]:9000 [127.0.0.1]:9000\n\
                   dynamicforward 127.0.0.1:1080\nproxyjump bastion\n";
        assert_eq!(
            Effective::parse(out),
            Effective {
                forward_agent: false,
                forwards: vec![
                    "localforward 127.0.0.1:8080 localhost:80".into(),
                    "remoteforward [::1]:9000 [127.0.0.1]:9000".into(),
                    "dynamicforward 127.0.0.1:1080".into(),
                ],
                proxy: Some("bastion".into()),
            }
        );
        // an agent socket path is forwarding too; `none` is no proxy
        let e = Effective::parse("forwardagent /run/agent.sock\nproxycommand none\n");
        assert!(e.forward_agent);
        assert_eq!(e.proxy, None);
        assert_eq!(
            Effective::parse("forwardagent no\nproxycommand nc %h %p\n").proxy,
            Some("nc %h %p".into())
        );
    }

    // [D] a temp folder, the clock's runtime (R16 of the control-loops standard: the dial waits on its logs' changes, no
    // poll): a dial whose ssh printed a login and waits ends as `needs login` with the text, not at the bound
    #[cfg(all(unix, not(target_os = "android")))]
    #[test]
    fn a_dial_that_prints_a_login_ends_as_needs_login_before_its_bound() {
        saman::entry(|b| {
            let t = tempfile::tempdir().unwrap();
            let master = t.path().join(".ssh-connection-x");
            eitri::fs::create_dir_all(b, &master).unwrap();
            eitri::fs::write(b, master.join("log"), TAILSCALE).unwrap();
            let got = saman::block_on_current(super::openssh_impl::await_dial(
                std::future::pending::<Result<(), openssh::Error>>(),
                t.path(),
                Duration::from_secs(30),
                &super::openssh_impl::Said::new("r1"),
            ));
            assert_eq!(
                got,
                Err(LinkError::NeedsLogin(Login::Interactive {
                    url: Some("https://login.tailscale.com/a/1a2b3c4d5e".into()),
                }))
            );
        })
        .unwrap();
    }

    // [D] pure: a lost link keeps the words of the error under the crate's own, and of ssh's output only the line that
    // says the loss; what is no lost link has none
    #[cfg(all(unix, not(target_os = "android")))]
    #[test]
    fn a_lost_link_keeps_the_words_of_ssh() {
        let io = |s: &str| std::io::Error::other(s.to_string());
        let said = super::openssh_impl::Said::new("r1");
        assert_eq!(said.words(), None);
        let e = said.ssh_error(openssh::Error::Connect(io(
            "Permission denied (publickey).",
        )));
        assert!(matches!(e, LinkError::Refused(_)), "{e:?}");
        assert_eq!(said.words(), None);
        let e = said.ssh_error(openssh::Error::ChildIo(io("the pipe has gone")));
        assert_eq!(e, LinkError::Lost);
        let words = said.words().unwrap();
        assert!(words.ends_with(": the pipe has gone"), "{words}");
        let e = said.ssh_error(openssh::Error::Connect(io(
            "Load key \"/keys/id\": invalid format\r\nConnection closed by 10.0.0.7 port 22\r\n",
        )));
        assert_eq!(e, LinkError::Lost);
        assert_eq!(
            said.words().as_deref(),
            Some("Connection closed by 10.0.0.7 port 22")
        );
    }

    // ssh has no proxy variables of the job environment: a lost link says so, and names no value
    #[cfg(all(unix, not(target_os = "android")))]
    #[test]
    fn a_lost_link_says_that_ssh_has_no_proxy_variables() {
        bifrost::upstream::use_proxies(|name| {
            (name == "HTTPS_PROXY").then(|| "http://user:s3cretword@proxy.test:3128".into())
        });
        let said = super::openssh_impl::Said::new("box");
        said.lost("Connect", "Connection refused");
        let words = said.words().expect("words");
        assert!(words.starts_with("Connection refused "), "{words}");
        assert!(
            words.ends_with(super::openssh_impl::NO_PROXY_FOR_SSH),
            "{words}"
        );
        assert!(!words.contains("s3cretword"), "{words}");
    }
}
