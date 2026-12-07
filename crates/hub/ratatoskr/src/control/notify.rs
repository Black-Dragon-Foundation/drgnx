//! `sd_notify(3)`: the hub tells its service manager that it is ready, that it lives, that it is stopping and how long
//! the stop may take. With no `NOTIFY_SOCKET` (not under systemd, or a unit that is not `Type=notify`) nothing is sent.
//!
//! The messages are datagrams of `KEY=VALUE` lines to the socket named by `NOTIFY_SOCKET`: a path, or `@name` for an
//! abstract address (Linux). `WATCHDOG_USEC` is the period of the manager's watchdog; the hub pings at half of it.

use std::os::unix::net::UnixDatagram;
use std::time::Duration;

/// Where to send, and the watchdog's period.
pub struct Notifier {
    target: Option<Target>,
    watchdog: Option<Duration>,
}

enum Target {
    Path(std::path::PathBuf),
    #[cfg(any(target_os = "linux", target_os = "android"))]
    Abstract(Vec<u8>),
}

/// The abstract address `@NAME` names (Linux only).
#[cfg(any(target_os = "linux", target_os = "android"))]
fn abstract_target(name: &str) -> Option<Target> {
    Some(Target::Abstract(name.as_bytes().to_vec()))
}

/// No abstract addresses off Linux: nothing is sent.
#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn abstract_target(_name: &str) -> Option<Target> {
    None
}

impl Notifier {
    /// From `NOTIFY_SOCKET`, `WATCHDOG_USEC` and `WATCHDOG_PID` as the process has them. A watchdog meant for another pid
    /// (`WATCHDOG_PID` set and not ours) is none.
    pub fn from_env() -> Notifier {
        let var = |k: &str| std::env::var(k).ok();
        Notifier::from_vars(
            var("NOTIFY_SOCKET").as_deref(),
            var("WATCHDOG_USEC").as_deref(),
            var("WATCHDOG_PID").as_deref(),
            std::process::id(),
        )
    }

    /// [`Notifier::from_env`] with the values given (tests).
    pub fn from_vars(
        socket: Option<&str>,
        usec: Option<&str>,
        watchdog_pid: Option<&str>,
        pid: u32,
    ) -> Notifier {
        let target = socket.filter(|s| !s.is_empty()).and_then(|s| {
            if let Some(name) = s.strip_prefix('@') {
                return abstract_target(name);
            }
            s.starts_with('/')
                .then(|| Target::Path(std::path::PathBuf::from(s)))
        });
        let ours = watchdog_pid.is_none_or(|p| p.trim().parse::<u32>().ok() == Some(pid));
        let watchdog = usec
            .and_then(|u| u.trim().parse::<u64>().ok())
            .filter(|u| *u > 0 && ours)
            .map(Duration::from_micros);
        Notifier { target, watchdog }
    }

    /// The manager's watchdog period, when it has one for this process.
    pub fn watchdog(&self) -> Option<Duration> {
        self.watchdog
    }

    /// How often the hub pings: half the period, none without a watchdog.
    pub fn ping_every(&self) -> Option<Duration> {
        self.watchdog.map(|w| w / 2)
    }

    /// Send MSG (`READY=1`, `WATCHDOG=1`, `STOPPING=1`, `EXTEND_TIMEOUT_USEC=N`, joined by newlines). A failure is logged
    /// at debug: the manager may be gone, and the hub never waits on it.
    pub fn send(&self, msg: &str) {
        let Some(target) = &self.target else {
            return;
        };
        let sent = UnixDatagram::unbound().and_then(|s| match target {
            Target::Path(p) => s.send_to(msg.as_bytes(), p),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Target::Abstract(name) => {
                use std::os::linux::net::SocketAddrExt;
                let addr = std::os::unix::net::SocketAddr::from_abstract_name(name)?;
                s.send_to_addr(msg.as_bytes(), &addr)
            }
        });
        if let Err(e) = sent {
            tracing::debug!("sd_notify {msg:?}: {e}");
        }
    }

    /// Whether a manager listens at all (there is a socket to send to).
    pub fn active(&self) -> bool {
        self.target.is_some()
    }
}
