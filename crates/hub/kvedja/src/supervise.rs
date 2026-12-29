//! Starting and stopping a hub from the command line (design 3.2): `ensure` and `stop`.
//!
//! `ensure` pings; when nothing answers it starts a hub the way the platform supervises it, and waits for `ping`:
//!
//! | where | how | restarted on a crash |
//! |---|---|---|
//! | Linux with a user systemd | `systemd-run --user --unit=drgnx-hub-HASH --collect -p Restart=on-failure …` | yes; 75 forced, 1 2 3 never |
//! | macOS with a `gui/UID` domain | `launchctl bootstrap` of `<state>/hub/launchd.plist` (`kickstart` when loaded) | yes; `serve --supervisor launchd` maps 1 2 3 to 0 |
//! | otherwise (`RATATOSKR_SUPERVISOR=none`, containers) | the binary starts itself detached (`setsid`), `serve --supervisor self` | no; a restart re-executes it |
//!
//! A hub is started at the install's stable path whichever binary asks ([`unit_exe`]), and never while an update runs: the
//! update lock is looked at first, and `ensure` waits for its release (`wait_update`); the update's own `ensure` says its
//! pid in [`UPDATE_PID_VAR`].
//!
//! Only variable *names* go in an argv (`--setenv=NAME`), so no value, and no key, is ever in a command line.
//! Programs are the root-owned ones at fixed paths, never found through `PATH`.
//!
//! Both refuse a socket directory that is not this user's private one ([`client::trusted`]): a `/tmp` fallback
//! directory another user made first would otherwise name any of this user's processes in its lock.
//!
//! `stop` signals nothing unless the lock is really held: the lock file is probed with `flock` first, so a stale file
//! naming a live pid (a reused one) is "not running".  A held lock gets a `shutdown` over the socket; only when that
//! does not release it is SIGTERM sent, and only to the process listening on the hub's socket
//! ([`peer::listener_of`]; through a pidfd on Linux and Android) when it is the pid the lock names with the start
//! time it recorded ([`lock::signal_target`]).  Anything else is refused with "signal it yourself"; a command line or
//! an executable's path is never evidence.

use crate::client::{self, Client};
use crate::lock::{self, Holder, Procs};
use eykt::clock;
use runstav::paths::{self, Env};
use serde_json::json;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use stofn::peer;

/// How long `ensure` waits for the hub to answer `ping`.
pub const ENSURE_TIMEOUT: Duration = Duration::from_secs(5);

/// How long `stop` waits for the lock to be released.
pub const STOP_TIMEOUT: Duration = Duration::from_secs(15);

/// The names a supervisor passes on, each only when set (review I11): the directories (a long path would resolve
/// differently under systemd or launchd than in the editor without `TMPDIR` and `HOME`), drgnx's own (`DRGNX_DIR`: the
/// checkout, which the sandbox closes to agents), and the names the hub's agents use.
pub const SUPERVISOR_ENV: &[&str] = &[
    "DRGNX_DATA_DIR",
    "DRGNX_CONFIG_DIR",
    stig::SYSTEM_RUNTIME_VAR,
    stig::Xdg::State.var(),
    stig::Xdg::Data.var(),
    stig::Xdg::Config.var(),
    stig::Xdg::Cache.var(),
    stig::HOME_VAR,
    "TMPDIR",
    "TMP",
    "TEMP",
    "DRGNX_DIR",
    "DRGNX_RATATOSKR_LOG",
    "SSH_AUTH_SOCK",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "NO_PROXY",
    "ALL_PROXY",
    "http_proxy",
    "https_proxy",
    "no_proxy",
    "all_proxy",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NODE_EXTRA_CA_CERTS",
    "CLAUDE_CONFIG_DIR",
    "TERM",
    "COLORTERM",
    "DISPLAY",
    "WAYLAND_DISPLAY",
];

/// The 8 hex digits of `hub-HASH.sock`.
pub fn hash(socket: &Path) -> String {
    socket
        .file_stem()
        .map(|s| s.to_string_lossy().trim_start_matches("hub-").to_string())
        .unwrap_or_default()
}

/// The transient systemd unit of this data dir.
pub fn unit_name(hash: &str) -> String {
    format!("drgnx-hub-{hash}")
}

/// The launchd label of this data dir.
pub fn label(hash: &str) -> String {
    format!("org.blackdragonfoundation.drgnx-hub-{hash}")
}

/// The names of [`SUPERVISOR_ENV`] that are set (and not empty) in ENV.
pub fn present(env: &Env) -> Vec<&'static str> {
    SUPERVISOR_ENV
        .iter()
        .copied()
        .filter(|n| env.vars.get(*n).is_some_and(|v| !v.is_empty()))
        .collect()
}

/// The arguments of `systemd-run`: names only after `--setenv=`.  Exits 1 (cannot start), 2 (usage) and 3 (another
/// hub serves) are never restarted (`Restart=on-failure` alone restarts every non-zero exit until the start limit),
/// 75 always is.
pub fn systemd_args(unit: &str, exe: &Path, names: &[&str]) -> Vec<OsString> {
    let mut a: Vec<OsString> = [
        "--user",
        &format!("--unit={unit}"),
        "--collect",
        "-p",
        "Restart=on-failure",
        "-p",
        "RestartForceExitStatus=75",
        "-p",
        "RestartPreventExitStatus=1 2 3",
        "-p",
        "KillMode=mixed",
        // the hub says `READY=1` once its socket listens and pings `WATCHDOG=1` while its beats are live
        // (`control::notify`): a hub that hangs is restarted, a start that never ends is stopped
        "-p",
        "Type=notify",
        "-p",
        "NotifyAccess=main",
        "-p",
        "WatchdogSec=60",
        "-p",
        "TimeoutStartSec=60",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    a.extend(
        names
            .iter()
            .map(|n| OsString::from(format!("--setenv={n}"))),
    );
    a.push(exe.into());
    a.push("serve".into());
    a
}

fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// The launchd job of this data dir.  `serve --supervisor launchd` maps its exits 1, 2 and 3 to 0 (launchd restarts
/// on every non-zero exit and cannot be told otherwise), so `KeepAlive {SuccessfulExit: false}` restarts only a crash
/// and a 75.
pub fn launchd_plist(label: &str, exe: &Path, vars: &[(String, String)], log: &Path) -> String {
    let mut env = String::new();
    for (k, v) in vars {
        env.push_str(&format!(
            "    <key>{}</key><string>{}</string>\n",
            xml(k),
            xml(v)
        ));
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \x20 <key>Label</key><string>{label}</string>\n\
         \x20 <key>ProgramArguments</key>\n\
         \x20 <array>\n\
         \x20   <string>{exe}</string>\n\
         \x20   <string>serve</string>\n\
         \x20   <string>--supervisor</string>\n\
         \x20   <string>launchd</string>\n\
         \x20 </array>\n\
         \x20 <key>EnvironmentVariables</key>\n\
         \x20 <dict>\n{env}\x20 </dict>\n\
         \x20 <key>KeepAlive</key><dict><key>SuccessfulExit</key><false/></dict>\n\
         \x20 <key>ProcessType</key><string>Background</string>\n\
         \x20 <key>StandardErrorPath</key><string>{log}</string>\n\
         \x20 <key>StandardOutPath</key><string>{log}</string>\n\
         </dict>\n\
         </plist>\n",
        label = xml(label),
        exe = xml(&exe.to_string_lossy()),
        log = xml(&log.to_string_lossy()),
    )
}

/// FILE replaced by TEXT atomically, mode 0600 from the start (a temporary file beside it, never a link).
pub fn write_private(b: &saman::Blocking, file: &Path, text: &str) -> io::Result<()> {
    let mut name = file.as_os_str().to_owned();
    name.push(format!(".tmp-{}", std::process::id()));
    let tmp = PathBuf::from(name);
    annall::done(eitri::fs::remove_file(b, &tmp), "std::fs::remove_file");
    let written = (|| {
        let mut f = eitri::create_exclusive(b, &tmp, 0o600).map_err(std::io::Error::from)?;
        f.write_all(text.as_bytes())?;
        eitri::sync::file(b, &f)?;
        eitri::fs::rename(b, &tmp, file)
    })();
    if written.is_err() {
        annall::done(eitri::fs::remove_file(b, &tmp), "std::fs::remove_file");
    }
    written
}

/// `launchctl`, as far as `ensure` needs it: does a command succeed?
pub trait Launchctl {
    fn ok(&self, b: &saman::Blocking, args: &[&str]) -> bool;
}

/// The real `/bin/launchctl`.
pub struct RealLaunchctl(pub PathBuf);

impl Launchctl for RealLaunchctl {
    fn ok(&self, b: &saman::Blocking, args: &[&str]) -> bool {
        stofn::proc::Command::new(&self.0)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status(b)
            .is_ok_and(|s| s.success())
    }
}

/// What starting through launchd came to.
#[derive(Debug, PartialEq, Eq)]
pub enum Launched {
    Started,
    /// No `gui/UID` domain (an SSH session): the hub detaches itself instead.
    NoDomain,
}

/// Load the job at PLIST for LABEL in `gui/UID`: `bootstrap`, or `kickstart` when the label is already loaded (a
/// second `bootstrap` fails).  A loaded label whose plist CHANGED (a new `DRGNX_DIR`, a new `SSH_AUTH_SOCK` after
/// logging in again) is `bootout` first and bootstrapped again: `kickstart` would run it with the old arguments and
/// environment until logout (review M8).
pub fn launchd_start(
    b: &saman::Blocking,
    ctl: &dyn Launchctl,
    uid: u32,
    label: &str,
    plist: &Path,
    changed: bool,
) -> villa::Result<Launched> {
    let domain = format!("gui/{uid}");
    if !ctl.ok(b, &["print", &domain]) {
        return Ok(Launched::NoDomain);
    }
    let target = format!("{domain}/{label}");
    let loaded = ctl.ok(b, &["print", &target]);
    // a failed bootout leaves it loaded: the bootstrap below then fails and says so
    if loaded && changed {
        ctl.ok(b, &["bootout", &target]);
    }
    let (verb, arg): (&str, String) = if loaded && !changed {
        ("kickstart", target)
    } else {
        ("bootstrap", plist.to_string_lossy().into_owned())
    };
    let first = if verb == "kickstart" {
        vec![verb, arg.as_str()]
    } else {
        vec![verb, domain.as_str(), arg.as_str()]
    };
    if ctl.ok(b, &first) {
        Ok(Launched::Started)
    } else {
        Err(villa::Error::invalid(format!("launchctl {verb} failed")))
    }
}

/// `systemd-run` and `systemctl`, as far as `ensure` needs them.
pub trait Systemd {
    /// `systemd-run ARGS`: `Ok(Ok(()))` when it started the unit, `Ok(Err(stderr))` when it refused.
    fn run(&self, b: &saman::Blocking, args: &[OsString]) -> villa::Result<Result<(), String>>;
    /// UNIT's `ActiveState` (`active`, `activating`, `deactivating`, `inactive`, `failed`; empty when not known).
    fn state(&self, b: &saman::Blocking, unit: &str) -> String;
}

/// The real programs: `systemd-run`, and `systemctl` beside it when it is there.
pub struct RealSystemd {
    pub run: PathBuf,
    pub ctl: Option<PathBuf>,
}

impl Systemd for RealSystemd {
    fn run(&self, b: &saman::Blocking, args: &[OsString]) -> villa::Result<Result<(), String>> {
        let out = stofn::proc::Command::new(&self.run)
            .args(args)
            .stdin(Stdio::null())
            .output(b)
            .map_err(|e| villa::Error::invalid(format!("systemd-run: {e}")))?;
        if out.status.success() {
            Ok(Ok(()))
        } else {
            Ok(Err(String::from_utf8_lossy(&out.stderr).into_owned()))
        }
    }

    fn state(&self, b: &saman::Blocking, unit: &str) -> String {
        let Some(ctl) = &self.ctl else {
            return String::new();
        };
        stofn::proc::Command::new(ctl)
            .args(["--user", "show", "-p", "ActiveState", "--value", unit])
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .output(b)
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .unwrap_or_default()
    }
}

/// Start UNIT with ARGS through SD: Ok once a unit runs that will answer.  A unit that exists is a racing `ensure`'s
/// only when its hub ANSWERS (both then ping).  Any other unit that exists is the last hub's, still ending: `stop`
/// answers when that hub has let go of its lock, before its process and unit are gone, and the unit reads `active`
/// until then.  Its end is waited for on WAKE, and `systemd-run` runs again, until DEADLINE.  The end is asked for when
/// the unit is first met, and then `systemd-run` runs once more before the wait: an end in between is not lost, and a
/// start that meets no unit asks nothing.  A unit that stays says so: what `systemd-run` answered and the unit's state.
/// Where nothing tells of the unit's end (no bus of the user's answers), `systemd-run` can work still, so the start is not
/// refused: it waits on the hub's files until DEADLINE and tries again, and its error then says why it heard nothing.
pub fn systemd_start(
    b: &saman::Blocking,
    sd: &dyn Systemd,
    unit: &str,
    args: &[OsString],
    deadline: stund::real::Instant,
    wake: &mut dyn Wake,
    mut answers: impl FnMut() -> bool,
) -> villa::Result<()> {
    // whether the end of the unit is heard (none: not asked for yet), and the state said last
    let mut heard: Option<villa::Result<()>> = None;
    let mut told = None;
    loop {
        let said = match sd.run(b, args)? {
            Ok(()) => {
                wake.say(&format!("systemd-run started {unit}"));
                return Ok(());
            }
            Err(said) => said,
        };
        if !(said.contains("already exists") || said.contains("already loaded")) {
            return Err(villa::Error::invalid(format!(
                "systemd-run failed: {}",
                said.trim()
            )));
        }
        if answers() {
            wake.say(&format!("a hub answers and {unit} exists"));
            return Ok(());
        }
        let mut state = sd.state(b, unit);
        if state.is_empty() {
            state = "state unknown".into();
        }
        if clock::real_now() >= deadline {
            let deaf = match &heard {
                Some(Err(e)) => format!("; nothing here tells when it ends: {e}"),
                _ => String::new(),
            };
            return Err(villa::Error::timeout(format!(
                "gave up waiting for the end of the unit {unit} of the last hub: it is still there ({state}) and no hub answered yet; systemd-run said: {}{deaf}",
                said.trim()
            )));
        }
        if told.as_ref() != Some(&state) {
            wake.say(&format!("{unit} still exists ({state})"));
            told = Some(state);
        }
        match &heard {
            None => {}
            Some(Ok(())) => {
                wake.wake(For::Unit(unit), left(deadline));
            }
            // the one wait here whose own event is known to be missing: the unit's end wakes nothing, so this one can last
            // to the deadline. An error at once would refuse a start that `systemd-run` can still make
            Some(Err(_)) => {
                wake.wake(For::Files, left(deadline));
                continue;
            }
        }
        // before the next look; a connection that the bus closed is made again
        let armed = wake.arm(For::Unit(unit), left(deadline));
        if let Err(e) = &armed {
            wake.say(&format!(
                "nothing tells of the end of {unit}, so the wait is on the hub's files, to the deadline: {e}"
            ));
        }
        heard = Some(armed);
    }
}

/// What a wait of `ensure` and `stop` waits for. Every wait names it, and hears that thing's own event.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum For<'a> {
    /// The process with this pid ends. A word of [`For::Files`] ends the wait too.
    End(u32),
    /// One of the hub's files changes: its socket is made, its lock is written into (a new holder's pid, or the mark of a
    /// hub that stops) or closed by the last program that holds it, its log grows.
    Files,
    /// The systemd user unit of this name is gone, so that the name is free. A word of [`For::Files`] ends the wait too.
    Unit(&'a str),
}

/// The wait on the process PID, or on the files alone when none is known.
fn on(pid: Option<u32>) -> For<'static> {
    pid.map_or(For::Files, For::End)
}

/// What begins each line on a wait of `ensure` ([`Wake::say`]).
pub const WAITED: &str = "ensure wait:";

/// What a wait wakes on, in place of a look at a fixed pace. The rule for each wait here: the event is heard before the
/// look that the wait follows ([`Wake::arm`]) and stays heard, so what comes between a look and the next wait is kept; and
/// a wait that no event can end is an error at once, never a sleep to the deadline (but for one: [`systemd_start`] where no
/// bus answers).
pub trait Wake {
    /// Returns when WHAT came or a file of the hub changed, or after WITHIN at most: true for an event, false for the
    /// bound. WITHIN is the time left to the caller's deadline, which the user or the command sets: no event says that it
    /// came. The caller looks again after each wake.
    fn wake(&mut self, what: For<'_>, within: Duration) -> bool;

    /// Hears WHAT from now on: called before the look that the wait follows. It takes WITHIN at most. Err: no event tells
    /// of it here.
    fn arm(&mut self, what: For<'_>, _within: Duration) -> villa::Result<()> {
        match what {
            For::Unit(unit) => Err(villa::Error::unavailable(format!(
                "no event tells here of the end of the unit {unit}"
            ))),
            For::End(_) | For::Files => Ok(()),
        }
    }

    /// LINE on what the wait did, for the log.
    fn say(&mut self, line: &str) {
        tracing::info!("{WAITED} {line}");
    }
}

/// The most text of the lines kept for the update and the hub's log: one line of the control socket holds them.
const SAID_MOST: usize = 3000;

/// The newest lines on what the waits did. The wakes of one wait are one line, however many they are.
#[derive(Default)]
struct Said(Vec<Line>);

struct Line {
    /// The time since the start, and of a wait its beginning and its last wake.
    from: Duration,
    to: Duration,
    /// What the wait was for, and how many times it woke (none: a line that is not a wait's).
    wait: Option<(String, usize)>,
    text: String,
}

impl Line {
    fn text(&self) -> String {
        let (from, to) = (self.from.as_secs_f64(), self.to.as_secs_f64());
        match &self.wait {
            None => format!("{WAITED} +{from:.3} s {}", self.text),
            Some((what, times)) => format!(
                "{WAITED} +{from:.3} s to +{to:.3} s, {what}, {times} wakes, the last: {}",
                self.text
            ),
        }
    }
}

impl Said {
    fn line(&mut self, at: Duration, text: &str) {
        self.keep(Line {
            from: at,
            to: at,
            wait: None,
            text: text.to_owned(),
        });
    }

    /// A wait for WHAT that began at FROM woke at TO, as WHY says.
    fn woke(&mut self, what: For<'_>, from: Duration, to: Duration, why: &str) {
        let what = format!("{what:?}");
        // the waits since the last line that is not a wait's: they can take turns
        for line in self.0.iter_mut().rev() {
            match &mut line.wait {
                None => break,
                Some((same, times)) if *same == what => {
                    *times += 1;
                    line.to = to;
                    line.text = why.to_owned();
                    return;
                }
                Some(_) => {}
            }
        }
        self.keep(Line {
            from,
            to,
            wait: Some((what, 1)),
            text: why.to_owned(),
        });
    }

    /// LINE is kept, and the oldest ones go when the text is too long.
    fn keep(&mut self, line: Line) {
        self.0.push(line);
        while self.0.len() > 1 && self.0.iter().map(|l| l.text().len()).sum::<usize>() > SAID_MOST {
            self.0.remove(0);
        }
    }
}

/// The OS's wake: a pidfd for the process and an inotify watch of the hub's files (Linux), or a kqueue's `EVFILT_PROC`
/// and `EVFILT_VNODE` (a Mac) ([`jord::linux::jobwait::Wait`]), and systemd's signal for a unit
/// ([`crate::unit_end`]). Where the OS gives no event for a process or a file, the wait is a short bound.
pub struct OsWake<'a> {
    b: &'a saman::Blocking,
    /// The folder of the hub's socket.
    dir: PathBuf,
    /// The hub's log folder, for a wait on the start's progress: a file made in it (a day roll) and a write to its
    /// newest file wake the wait too.
    log: Option<PathBuf>,
    /// The hub's lock file: a write into it wakes the wait.
    lock: Option<PathBuf>,
    /// The armed wait: its watches stay for the whole wait, so an event between two looks stays in it.
    armed: Option<Armed>,
    /// The unit whose end rings the armed wait.
    #[cfg(target_os = "linux")]
    unit: Option<crate::unit_end::UnitEnd>,
    since: stund::real::Instant,
    said: Said,
}

/// The watches of one wait.
struct Armed {
    wait: jord::linux::jobwait::Wait,
    /// The process watched (none: our own, so only the files wake the wait).
    pid: Option<u32>,
    /// The log file that is watched.
    log: Option<PathBuf>,
    /// The lock's file is watched.
    lock: bool,
    /// A file or folder could not be watched: the wait is a short bound, as where the OS has no events.
    blind: bool,
}

/// Whether the watch of WHAT was set.
fn watched(set: io::Result<()>, what: &str) -> bool {
    match set {
        Ok(()) => true,
        Err(e) => {
            tracing::info!("{WAITED} {what} cannot be watched: {e}");
            false
        }
    }
}

impl<'a> OsWake<'a> {
    /// The wake for a hub whose socket is in DIR.
    pub fn new(b: &'a saman::Blocking, dir: &Path) -> OsWake<'a> {
        OsWake {
            b,
            dir: dir.to_path_buf(),
            log: None,
            lock: None,
            armed: None,
            #[cfg(target_os = "linux")]
            unit: None,
            since: clock::real_now(),
            said: Said::default(),
        }
    }

    /// The same wake, which also wakes on the hub's log in LOG (the start's progress lines).
    pub fn with_log(mut self, log: PathBuf) -> OsWake<'a> {
        self.log = Some(log);
        self
    }

    /// The same wake, which also wakes on a write into the hub's lock file LOCK.
    pub fn with_lock(mut self, lock: PathBuf) -> OsWake<'a> {
        self.lock = Some(lock);
        self
    }

    /// The newest lines on the waits, each with [`WAITED`] and the seconds since this wake was made.
    pub fn said(&self) -> Vec<String> {
        self.said.0.iter().map(Line::text).collect()
    }

    /// Sets each watch that is not set yet: the folders, and the files that have come since. True when one was set now: what
    /// came before it was not heard, so the caller looks again before it waits. Err: the OS has no such events.
    fn watch_files(&mut self) -> io::Result<bool> {
        let mut new = false;
        if self.armed.is_none() {
            // our own pidfd is readable only when we end
            let wait = jord::linux::jobwait::Wait::new(std::process::id())?;
            let mut blind = !watched(wait.watch_made(&self.dir), "the socket's folder");
            if let Some(log) = &self.log
                && eitri::fs::present(self.b, log)
            {
                blind |= !watched(wait.watch_made(log), "the hub's log folder");
            }
            self.armed = Some(Armed {
                wait,
                pid: None,
                log: None,
                lock: false,
                blind,
            });
            new = true;
        }
        let Some(armed) = &mut self.armed else {
            return Ok(new);
        };
        if let Some(lock) = &self.lock
            && !armed.lock
            && eitri::fs::present(self.b, lock)
        {
            armed.lock = watched(armed.wait.watch_lock(lock), "the hub's lock file");
            armed.blind |= !armed.lock;
            new |= armed.lock;
        }
        // a day roll makes a newer log file
        if let Some(log) = &self.log
            && let Some(newest) = crate::start_wait::newest_log(self.b, log)
            && armed.log.as_ref() != Some(&newest)
        {
            if watched(armed.wait.watch_written(&newest), "the hub's log file") {
                armed.log = Some(newest);
                new = true;
            } else {
                armed.blind = true;
            }
        }
        Ok(new)
    }

    /// The end of UNIT rings the armed wait from now on.
    #[cfg(target_os = "linux")]
    fn hear_unit(&mut self, unit: &str, within: Duration) -> villa::Result<()> {
        if self.unit.as_ref().is_some_and(|u| u.hears(unit)) {
            return Ok(());
        }
        let Some(armed) = &self.armed else {
            return Err(villa::Error::unavailable("this system has no wait to ring"));
        };
        self.unit = None;
        self.unit = Some(crate::unit_end::UnitEnd::hear(
            self.b,
            unit,
            armed.wait.ringer(),
            within,
        )?);
        Ok(())
    }

    /// systemd is Linux's.
    #[cfg(not(target_os = "linux"))]
    fn hear_unit(&mut self, unit: &str, _within: Duration) -> villa::Result<()> {
        Err(villa::Error::unavailable(format!(
            "no event tells here of the end of the unit {unit}"
        )))
    }
}

impl Wake for OsWake<'_> {
    fn arm(&mut self, what: For<'_>, within: Duration) -> villa::Result<()> {
        if let Err(e) = self.watch_files() {
            tracing::info!("{WAITED} this system has no events for files and processes: {e}");
        }
        match what {
            For::Unit(unit) => self.hear_unit(unit, within),
            // a process that ended before the wait is a word of the wait too: nothing to hear ahead
            For::End(_) | For::Files => Ok(()),
        }
    }

    fn wake(&mut self, what: For<'_>, within: Duration) -> bool {
        use jord::linux::jobwait::NO_PIDFD_EVERY;
        let begun = self.since.elapsed();
        let new = self.watch_files();
        let (Ok(new), Some(armed)) = (new, &mut self.armed) else {
            // no pidfd, inotify or kqueue here (an OS other than Linux and macOS, or a kernel before 5.3): the bound
            // alone, at the pace the job-exec wait has where it has none
            stund::real::sleep_blocking(within.min(NO_PIDFD_EVERY));
            return false;
        };
        if new {
            return true;
        }
        let pid = match what {
            For::End(pid) => Some(pid),
            For::Files | For::Unit(_) => None,
        };
        if armed.pid != pid {
            match armed.wait.watch_end(pid.unwrap_or_else(std::process::id)) {
                Ok(()) => armed.pid = pid,
                // no such process: it ended, which is the word
                Err(e) if pid.is_some() && e.raw_os_error() == Some(libc::ESRCH) => {
                    let now = self.since.elapsed();
                    self.said.woke(what, begun, now, "the process had ended");
                    return true;
                }
                Err(_) => {
                    stund::real::sleep_blocking(within.min(NO_PIDFD_EVERY));
                    return false;
                }
            }
        }
        let bound = if armed.blind {
            within.min(NO_PIDFD_EVERY)
        } else {
            within
        };
        let woke = armed.wait.until(self.b, bound);
        if woke.exit {
            // an ended process stays a word: the next wait sets its own
            annall::done(
                armed.wait.watch_end(std::process::id()),
                "watch our own process",
            );
            armed.pid = None;
        }
        let why = match (woke.exit, woke.changed) {
            (true, _) => "the process ended",
            (false, true) => "an event came",
            (false, false) => "no event within the bound",
        };
        tracing::debug!("{WAITED} {what:?}: {why} (bound {bound:?})");
        self.said.woke(what, begun, self.since.elapsed(), why);
        woke.exit || woke.changed
    }

    fn say(&mut self, line: &str) {
        tracing::info!("{WAITED} {line}");
        self.said.line(self.since.elapsed(), line);
    }
}

/// The wake of an `ensure` for the hub of SOCKET, whose log folder is LOG. A folder that is not there (no hub has run for
/// this user yet) has no watch, so it is made first, private as the hub makes it; one that is there keeps its mode. The
/// wake is armed before the first look of the `ensure`, and stays armed for all its waits.
fn ensure_wake<'a>(b: &'a saman::Blocking, socket: &Path, log: PathBuf) -> OsWake<'a> {
    let dir = socket.parent().unwrap_or(Path::new("/"));
    for folder in [dir, &log] {
        if !eitri::fs::present(b, folder) {
            // a folder that cannot be made: the hub's own start says why
            annall::done(paths::private_dir(b, folder), "make the hub's folder");
        }
    }
    let mut wake = OsWake::new(b, dir)
        .with_log(log)
        .with_lock(paths::lock_path(socket));
    annall::done(wake.arm(For::Files, Duration::ZERO), "arm the wait");
    wake
}

/// The time left until DEADLINE.
fn left(deadline: stund::real::Instant) -> Duration {
    deadline.saturating_duration_since(clock::real_now())
}

/// Wait until DEADLINE for process PID to have exited, waking on WAKE between looks: `Ok` once it has; `Elapsed` when
/// the deadline came first (the process was still there at the last look: nothing more is known).
pub fn wait_exit(
    procs: &impl Procs,
    pid: u32,
    deadline: stund::real::Instant,
    wake: &mut dyn Wake,
) -> Result<(), stund::Elapsed> {
    while procs.alive(pid) {
        if clock::real_now() >= deadline {
            return Err(stund::Elapsed);
        }
        wake.wake(For::End(pid), left(deadline));
    }
    Ok(())
}

/// One wait after a look at a lock that is held and whose file names PID as the holder; the caller then looks again.
///
/// A process PID that is here is waited for. One that is not here is no proof that the holder ended: a hub that has just
/// taken the lock has not written its pid yet, a hub in another container has a pid that names nobody here, and a
/// program that an ended hub started can hold the lock for it. Each of them tells of itself by the hub's files
/// ([`For::Files`]): the pid or the mark is written, the socket is made, the lock's file is closed. The close comes a
/// moment before the lock is free, so the wait after a word (AGAIN) is a short one, also when a process PID is here: the
/// number can be another program's by now. Where the OS does not tell of a close, each wait for the files is a short one.
fn wait_holder(
    procs: &impl Procs,
    pid: Option<u32>,
    again: &mut bool,
    deadline: stund::real::Instant,
    wake: &mut dyn Wake,
) {
    let here = pid.filter(|p| procs.alive(*p));
    let within = if *again || (here.is_none() && !jord::linux::jobwait::HEARS_CLOSE) {
        left(deadline).min(LOOK_AGAIN)
    } else {
        left(deadline)
    };
    *again = wake.wake(on(here), within);
}

/// PATH when it is a file owned by root that no one else can write, in a directory the same holds for.
fn trusted(b: &saman::Blocking, path: &Path) -> bool {
    let safe = |p: &Path| {
        eitri::fs::metadata(b, p).is_ok_and(|m| m.uid() == 0 && m.permissions().mode() & 0o022 == 0)
    };
    eitri::fs::is_file(b, path) && safe(path) && path.parent().is_some_and(safe)
}

/// The first of CANDIDATES that is [`trusted`].
fn program(b: &saman::Blocking, candidates: &[&str]) -> Option<PathBuf> {
    candidates.iter().map(PathBuf::from).find(|p| trusted(b, p))
}

/// How `ensure` starts a hub here.
#[derive(Debug, PartialEq, Eq)]
pub enum Mode {
    Systemd(PathBuf),
    Launchd(PathBuf),
    /// The hub detaches itself; WHY is what made it not use a supervisor (none: it was asked not to).
    SelfDetach(Option<String>),
}

/// The supervisor for ENV: `RATATOSKR_SUPERVISOR=none` is none; Linux with a user systemd (the manager's directory
/// in `XDG_RUNTIME_DIR`) is systemd; macOS is launchd (its domain is checked when it starts).
pub fn choose(b: &saman::Blocking, env: &Env) -> Mode {
    if env.vars.get("RATATOSKR_SUPERVISOR").map(String::as_str) == Some("none") {
        return Mode::SelfDetach(None);
    }
    if cfg!(target_os = "macos") {
        return match program(b, &["/bin/launchctl"]) {
            Some(p) => Mode::Launchd(p),
            None => Mode::SelfDetach(Some("no /bin/launchctl".into())),
        };
    }
    // Android stance: systemd and launchd are desktop facts, so the hub detaches itself there (a service is later work).
    if cfg!(target_os = "android") {
        return Mode::SelfDetach(Some("no supervisor on Android".into()));
    }
    let manager = env
        .vars
        .get(stig::SYSTEM_RUNTIME_VAR)
        .filter(|r| r.starts_with('/'))
        .is_some_and(|r| eitri::fs::is_dir(b, Path::new(r).join("systemd")));
    if !manager {
        return Mode::SelfDetach(Some("no systemd user manager".into()));
    }
    match draugr::places::trusted_program(b, "systemd-run") {
        Ok(p) => Mode::Systemd(p),
        Err(_) => Mode::SelfDetach(Some("no root-owned systemd-run".into())),
    }
}

/// Start this binary detached from the caller: a session of its own (`setsid`), stdio on `/dev/null`, running `serve
/// --supervisor self`.  Nothing above stderr is inherited, a descriptor a caller left inheritable included
/// ([`isolate`]).  The child is handed back so the caller can see it end early.
pub fn detach(b: &saman::Blocking, exe: &Path) -> io::Result<draugr::StdChild> {
    draugr::spawn_direct(
        b,
        &detached(exe, ["serve", "--supervisor", "self"]),
        &quiet(),
    )
}

/// The spec of EXE with ARGS as a session of its own (`setsid`), our environment. What it inherits stops at stderr:
/// every descriptor from 3 up is close-on-exec in the child, whatever the caller left inheritable (draugr's start).
fn detached<const N: usize>(exe: &Path, args: [&str; N]) -> draugr::Spec {
    draugr::Spec {
        program: exe.to_path_buf(),
        args: args.iter().map(OsString::from).collect(),
        // the update's pid is for the `ensure` it runs, not for the hub that `ensure` starts
        env: stig::vars()
            .into_iter()
            .filter(|(k, _)| k != UPDATE_PID_VAR)
            .collect(),
        cwd: None,
        stdin_null: true,
        pass_fds: Vec::new(),
        new_session: true,
    }
}

/// A child whose stdout and stderr are `/dev/null`.
fn quiet() -> draugr::Opts {
    draugr::Opts {
        stdout: draugr::Redirect::Null,
        stderr: draugr::Redirect::Null,
        ..draugr::Opts::default()
    }
}

/// What `ensure` runs once nothing answers, until DEADLINE.  Err is the reason it could not start one.
fn start(
    b: &saman::Blocking,
    env: &Env,
    socket: &Path,
    exe: &Path,
    deadline: stund::real::Instant,
    wake: &mut dyn Wake,
) -> villa::Result<Option<draugr::StdChild>> {
    let h = hash(socket);
    match choose(b, env) {
        Mode::Systemd(prog) => {
            let unit = unit_name(&h);
            let args = systemd_args(&unit, exe, &present(env));
            let sd = RealSystemd {
                run: prog,
                ctl: draugr::places::trusted_program(b, "systemctl").ok(),
            };
            systemd_start(b, &sd, &unit, &args, deadline, wake, || {
                client::ping(b, socket, Duration::from_secs(1))
                    .pid()
                    .is_some()
            })?;
            Ok(None)
        }
        Mode::Launchd(prog) => {
            let state = paths::state_dir(env).join("hub");
            paths::private_dir(b, &state)?;
            let plist = state.join("launchd.plist");
            let vars: Vec<(String, String)> = present(env)
                .into_iter()
                .filter_map(|n| env.vars.get(n).map(|v| (n.to_string(), v.clone())))
                .collect();
            let text = launchd_plist(&label(&h), exe, &vars, &state.join("launchd.log"));
            let changed =
                eitri::fs::read_to_string(b, &plist).ok().as_deref() != Some(text.as_str());
            write_private(b, &plist, &text)
                .map_err(|e| villa::Error::io(format!("{}: {e}", plist.display())))?;
            match launchd_start(
                b,
                &RealLaunchctl(prog),
                env.uid,
                &label(&h),
                &plist,
                changed,
            )? {
                Launched::Started => Ok(None),
                Launched::NoDomain => {
                    annall::err_line(&format!(
                        "drgnx ensure: no gui/{} launchd domain (an SSH session?): the hub detaches itself and is not restarted on a crash",
                        env.uid
                    ));
                    detach(b, exe)
                        .map(Some)
                        .map_err(|e| villa::Error::invalid(e.to_string()))
                }
            }
        }
        Mode::SelfDetach(why) => {
            if let Some(why) = why {
                annall::err_line(&format!(
                    "drgnx ensure: {why}: the hub detaches itself and is not restarted on a crash"
                ));
            }
            detach(b, exe)
                .map(Some)
                .map_err(|e| villa::Error::invalid(e.to_string()))
        }
    }
}

/// The newest error the hub logged, for a wait that timed out: the last ERROR line of the newest log file.
fn log_reason(b: &saman::Blocking, env: &Env) -> Option<(String, PathBuf)> {
    let file = crate::start_wait::newest_log(b, &crate::start_wait::log_dir(env))?;
    let text = eitri::fs::read(b, &file).ok()?;
    let tail = &text[text.len().saturating_sub(1 << 16)..];
    let reason = String::from_utf8_lossy(tail)
        .lines()
        .rev()
        .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
        .find(|v| v["level"] == "ERROR")
        .and_then(|v| v["fields"]["message"].as_str().map(str::to_string));
    reason.map(|r| (r, file))
}

/// The path a supervisor starts the hub at: when the data folder has an install, always its stable path (`bin/drgnx`,
/// through `current`), whichever binary asked for the start. A client that runs from a version folder (a bridge, a `jobs
/// check` started before an update) holds an old build: its own path would start that build after a swap of `current`. A
/// supervisor that restarts the hub after a swap also starts the new build. EXE, the binary that runs, is the answer only
/// where there is no install (a development tree).
pub fn unit_exe(b: &saman::Blocking, env: &Env, exe: &Path) -> PathBuf {
    let stable = crate::update::links::layout_of(env).stable_of(b);
    if eitri::fs::present(b, &stable) {
        stable
    } else {
        exe.to_path_buf()
    }
}

/// `ensure`: the exit code (0 running, 1 not started).
pub fn ensure(b: &saman::Blocking, env: &Env, timeout: Duration) -> i32 {
    ensure_say(b, env, timeout, true)
}

/// `ensure` for a command that has output of its own (`graph`): the socket path is not printed.
pub fn ensure_quiet(b: &saman::Blocking, env: &Env, timeout: Duration) -> i32 {
    ensure_say(b, env, timeout, false)
}

fn ensure_say(b: &saman::Blocking, env: &Env, timeout: Duration, say: bool) -> i32 {
    let socket = paths::socket_path(b, env);
    // a socket directory that is not this user's private one: nothing there is trusted, and no hub could start there
    if let Some(why) = client::refused(b, &socket) {
        annall::err_line(&format!("drgnx ensure: {why}"));
        return 1;
    }
    if client::ping(b, &socket, Duration::from_secs(1))
        .pid()
        .is_some()
    {
        if say {
            annall::out_line(&(socket.display()).to_string());
        }
        return 0;
    }
    let own = env
        .vars
        .get(UPDATE_PID_VAR)
        .and_then(|p| p.parse::<u32>().ok());
    let mut wake = ensure_wake(b, &socket, crate::start_wait::log_dir(env));
    let code = bring_up(b, env, &socket, timeout, say, own, &mut wake);
    // the update shows them when its start of the hub was slow
    if own.is_some() {
        for line in wake.said() {
            annall::err_line(&line);
        }
    }
    // the hub keeps them in its log: the log has one writer
    if code == 0 {
        crate::control::client::note(b, &socket, &wake.said(), Duration::from_secs(2));
    }
    code
}

/// The program that alone serves the stores, when the record of the install names one: the links are made from the
/// record first, so the program is that version's, whichever program asked.
fn current_program(
    b: &saman::Blocking,
    env: &Env,
    layout: &crate::update::swap::Layout,
) -> villa::Result<Option<PathBuf>> {
    let Some(state) = runstav::install::read(b, &paths::data_dir(env))? else {
        return Ok(None);
    };
    if state.owner().is_none() {
        return Ok(None);
    }
    crate::update::record::links(b, layout, &state)?;
    Ok(Some(layout.stable_of(b)))
}

/// `ensure` when nothing answered on SOCKET: the waits (each on WAKE) and the start. OWN is the pid of the update whose
/// own `ensure` this is.
fn bring_up(
    b: &saman::Blocking,
    env: &Env,
    socket: &Path,
    timeout: Duration,
    say: bool,
    own: Option<u32>,
    wake: &mut OsWake<'_>,
) -> i32 {
    let lock_path = paths::lock_path(socket);
    let deadline = clock::real_now() + timeout;
    // an update owns the hub's start and stop while it runs: no client starts a hub under it (it would start the build the
    // update is replacing). The update's own `ensure` says its pid and goes on. The lock is the update's own file, so the
    // wait ends when the update ends; the looks are the only way to see that (the lock raises no event for a reader).
    // The look alone is not enough: this `ensure` may wait below for a hub that holds its lock and does not answer, and an
    // update that begins meanwhile stops that hub; so a client's `ensure` holds the update's gate shared from here until it
    // returns, and the update, which holds it exclusive, never runs while a start is under way (`update::gate`; the c41
    // install of 2026-12-20). An update holds the gate only while it holds its lock, so a gate refused is a look again.
    let layout = crate::update::links::layout_of(env);
    let update_lock = layout.lock();
    // an older build made this folder with the user's umask, and the lock in it is believed only when it is private: it is
    // corrected before the first look. One that is not there has no update in it, and the hub makes it
    if eitri::fs::present(b, &layout.root)
        && let Err(e) = layout.make_private(b, &|line| {
            annall::err_line(&format!("drgnx ensure: {line}"));
        })
    {
        annall::err_line(&format!("drgnx ensure: {}", unread_lock(&e)));
        return 1;
    }
    let _gate = match pass_update(
        &mut || lock::holder(b, &update_lock),
        &mut || crate::update::gate::shared(b, &layout.gate()),
        own,
        deadline,
        &clock::real_now,
        wake,
    ) {
        Ok(gate) => gate,
        Err(Updating::Runs(pid)) => {
            annall::err_line(&format!(
                "drgnx ensure: an update runs (pid {}) and owns the hub until it ends: try again then",
                pid.map_or_else(|| "unknown".to_string(), |p| p.to_string())
            ));
            return 1;
        }
        Err(Updating::Unread(why)) => {
            annall::err_line(&format!("drgnx ensure: {why}"));
            return 1;
        }
    };
    // the update's last step started the hub
    if client::ping(b, socket, Duration::from_secs(1))
        .pid()
        .is_some()
    {
        if say {
            annall::out_line(&(socket.display()).to_string());
        }
        return 0;
    }
    // a hub that has stopped serving still writes its store's queue under the lock: no second hub starts on that store
    // until it has ended (a killed one releases the lock at once)
    let pid_text = |pid: Option<u32>| pid.map_or_else(|| "unknown".to_string(), |p| p.to_string());
    let clear = ending(
        &mut || lock::holder(b, &lock_path),
        &mut || {
            client::ping(b, socket, Duration::from_secs(1))
                .pid()
                .is_some()
        },
        &lock::System,
        deadline,
        wake,
    );
    wake.say(&format!("the look at the hub's lock ended with {clear:?}"));
    match clear {
        Ok(Clear::Free) => {}
        Ok(Clear::Serving) => {
            if say {
                annall::out_line(&(socket.display()).to_string());
            }
            return 0;
        }
        Err(Held::Ending(pid)) => {
            annall::err_line(&format!(
                "drgnx ensure: a hub is ending here (pid {}): it still writes its store; try again once it has ended",
                pid_text(pid)
            ));
            return 1;
        }
        Err(Held::NotServing(pid)) => {
            annall::err_line(&format!(
                "drgnx ensure: a hub holds the lock here (pid {}) and does not answer on its socket: no second hub starts",
                pid_text(pid)
            ));
            return 1;
        }
        Err(Held::Nameless(pid)) => {
            annall::err_line(&format!(
                "drgnx ensure: the hub's lock is still held, but the process that it names (pid {pid}) is not here: a program that an ended hub started holds it, or a hub in another container; no second hub starts"
            ));
            return 1;
        }
        Err(Held::Unreadable(kind)) => {
            annall::err_line(&format!(
                "drgnx ensure: the hub's lock cannot be read ({kind}): no second hub starts"
            ));
            return 1;
        }
    }
    let exe = match current_program(b, env, &layout) {
        Ok(Some(current)) => current,
        Ok(None) => match crate::idle::resolve_exe(b) {
            Ok(e) => unit_exe(b, env, e),
            Err(e) => {
                annall::err_line(&format!("drgnx ensure: cannot find its own path: {e}"));
                return 1;
            }
        },
        Err(e) => {
            annall::err_line(&format!("drgnx ensure: {e}"));
            return 1;
        }
    };
    // the hub's log as it is now: the start's progress is what the hub writes after this
    let start_log = crate::start_wait::StartLog::mark(b, crate::start_wait::log_dir(env));
    let mut child = match start(b, env, socket, &exe, deadline, wake) {
        Ok(c) => c,
        Err(e) => {
            annall::err_line(&format!("drgnx ensure: cannot start a hub: {e}"));
            return 1;
        }
    };
    // TIMEOUT is the bound of the hub's SILENCE: the wait goes on while the hub's start log shows progress
    let silent = match crate::start_wait::await_progress(
        &mut || {
            client::ping(b, socket, Duration::from_secs(1))
                .pid()
                .is_some()
        },
        &mut child,
        timeout,
        false,
        &clock::real_now,
        &mut || start_log.seen(b),
        wake,
    ) {
        Ok(()) => {
            if say {
                annall::out_line(&(socket.display()).to_string());
            }
            return 0;
        }
        Err(silent) => silent,
    };
    let ended = silent.ended;
    let last = silent
        .last
        .map_or_else(String::new, |l| format!(" (its last line: {l})"));
    let why = match (log_reason(b, env), ended) {
        (Some((r, file)), _) => format!("{r} (log: {})", file.display()),
        (None, Some(s)) => format!(
            "the hub ended with {s} (log: {}/hub/log)",
            paths::state_dir(env).display()
        ),
        (None, None) => format!(
            "no answer on {} (log: {}/hub/log)",
            socket.display(),
            paths::state_dir(env).display()
        ),
    };
    annall::err_line(&format!(
        "drgnx ensure: the hub did not answer and was silent for {} s{last}: {why}",
        timeout.as_secs()
    ));
    1
}

/// The hub that `stop` asks, when the lock's words prove which process it is: that process runs here and started when the
/// lock says. (A pid alone proves nothing: in another container it is another process, or none.)
struct Asked {
    pid: u32,
    start: u64,
}

impl Asked {
    /// The hub that a lock with PID and START names. STARTED is the start time of a process that runs.
    fn of(
        pid: Option<u32>,
        start: Option<u64>,
        started: impl Fn(u32) -> Option<u64>,
    ) -> Option<Asked> {
        let asked = Asked {
            pid: pid?,
            start: start?,
        };
        (started(asked.pid) == Some(asked.start)).then_some(asked)
    }

    /// Whether it has ended, by STARTED. A hub that answers (ANSWERS) on one of its sockets is never ended: it is the one
    /// that was asked, or the next one.
    fn ended(
        &self,
        started: impl Fn(u32) -> Option<u64>,
        answers: &mut dyn FnMut() -> bool,
    ) -> bool {
        started(self.pid) != Some(self.start) && !answers()
    }
}

/// Why `stop` does not say that the hub stopped.
#[derive(Debug)]
enum Unstopped {
    /// It had not, when the time was up.
    Late,
    /// The lock cannot be read: whether a hub runs is not known.
    Unread(io::Error),
}

/// Wait up to WITHIN for the hub holding the lock at PATH to have stopped: the lock released, or marked stopping (it
/// serves no more and only finishes its store's queue, under the lock: [`lock::Lock::mark_stopping`]).
/// LOOK is the lock's holder; ENDED says that the hub that was asked is known to have ended ([`Asked`]), so that it has
/// stopped although a program that it started still holds the lock; WAKE is the hub's end, or a word of the lock's file.
fn wait_stopped(
    look: &mut dyn FnMut() -> io::Result<Holder>,
    ended: &mut dyn FnMut() -> bool,
    procs: &impl Procs,
    within: Duration,
    wake: &mut dyn Wake,
) -> Result<(), Unstopped> {
    let deadline = clock::real_now() + within;
    let mut again = false;
    loop {
        let pid = match look() {
            Ok(Holder::Ratatoskr {
                pid,
                stopping: false,
                ..
            }) => pid,
            Ok(_) => return Ok(()),
            Err(e) => return Err(Unstopped::Unread(e)),
        };
        if ended() {
            return Ok(());
        }
        if clock::real_now() >= deadline {
            return Err(Unstopped::Late);
        }
        wait_holder(procs, pid, &mut again, deadline, wake);
    }
}

/// Why `ensure` starts no hub: the lock is held when the wait for it ran out, or it cannot be read.  What was seen at the
/// last look, not a word on what the hub does now.
#[derive(Debug, PartialEq, Eq)]
enum Held {
    /// A hub marked its lock stopping and was still ending (its pid, when the file names one).
    Ending(Option<u32>),
    /// A hub holds the lock and does not answer on its socket (starting, or stuck).
    NotServing(Option<u32>),
    /// The lock is held, and the process that it names is not here: whose it is, is not known.
    Nameless(u32),
    /// The lock could not be read: whether a hub holds it is not known, so none is started.
    Unreadable(io::ErrorKind),
}

/// What a clear wait found.
#[derive(Debug, PartialEq, Eq)]
enum Clear {
    /// No hub holds the lock, and none that did is still there: a hub may start.
    Free,
    /// A hub holds the lock and answers on its socket: `ensure` uses it.
    Serving,
}

/// Wait until DEADLINE for the lock to be free, looking with LOOK (the lock's holder) and ANSWERS (does a hub answer on
/// the socket), waking on WAKE between looks (the holder's end, the socket made, or a write into the lock's file).  Only a
/// lock nobody holds is free (and a hub that ended on it: it has ended when its process is gone, not when it let go of the
/// lock; the lock goes first ([`lock::Lock`]'s drop), and a start in between met its unit still there).  A hub that holds
/// it and answers is [`Clear::Serving`].  A hub that ends, or one that does not answer, is waited out and then named in
/// [`Held`]: never a reason to start a second hub.  A lock that does not read is named at once: no event tells that it can
/// be read again.
fn ending(
    look: &mut dyn FnMut() -> io::Result<Holder>,
    answers: &mut dyn FnMut() -> bool,
    procs: &impl Procs,
    deadline: stund::real::Instant,
    wake: &mut dyn Wake,
) -> Result<Clear, Held> {
    let mut seen = None;
    let mut again = false;
    // what to say of a holder with this pid when the time is up
    let named = |pid: Option<u32>, held: Held| match pid.filter(|p| !procs.alive(*p)) {
        Some(p) => Held::Nameless(p),
        None => held,
    };
    loop {
        let late = clock::real_now() >= deadline;
        let pid = match look() {
            Ok(Holder::Ratatoskr {
                pid,
                stopping: true,
                ..
            }) => {
                if late {
                    return Err(named(pid, Held::Ending(pid)));
                }
                seen = pid.or(seen);
                pid
            }
            Ok(Holder::Ratatoskr {
                pid,
                stopping: false,
                ..
            }) => {
                if answers() {
                    return Ok(Clear::Serving);
                }
                if late {
                    return Err(named(pid, Held::NotServing(pid)));
                }
                pid
            }
            Err(e) => return Err(Held::Unreadable(e.kind())),
            Ok(Holder::Nobody) => {
                return match seen {
                    Some(pid) => wait_exit(procs, pid, deadline, wake)
                        .map(|()| Clear::Free)
                        .map_err(|_| Held::Ending(Some(pid))),
                    None => Ok(Clear::Free),
                };
            }
        };
        wait_holder(procs, pid, &mut again, deadline, wake);
    }
}

/// The variable that `update` sets in the `ensure` it runs itself: the update's own pid. An `ensure` that finds the update
/// lock held by that pid is the update's, and does not wait for it.
pub const UPDATE_PID_VAR: &str = "RATATOSKR_UPDATE_PID";

/// Wait until DEADLINE for the update lock to be free, looking with LOOK (the lock's holder), waking on WAKE between looks
/// (the update's end).
/// OWN is the pid of the update this `ensure` belongs to (none: a client's own `ensure`). `Err` holds the pid of the update
/// that still ran at the deadline, or says that the lock cannot be read: then it is not known whether an update runs.
fn wait_update(
    look: &mut dyn FnMut() -> io::Result<Holder>,
    own: Option<u32>,
    deadline: stund::real::Instant,
    now: &dyn Fn() -> stund::real::Instant,
    wake: &mut dyn Wake,
) -> Result<(), Updating> {
    // the last wake was an event
    let mut woke = false;
    loop {
        let pid = match look() {
            Ok(Holder::Nobody) => return Ok(()),
            Ok(Holder::Ratatoskr { pid, .. }) => pid,
            Err(e) => return Err(Updating::Unread(unread_lock(&e))),
        };
        if own.is_some() && own == pid {
            return Ok(());
        }
        let at = now();
        if at >= deadline {
            return Err(Updating::Runs(pid));
        }
        let within = deadline.saturating_duration_since(at);
        // an event came and the lock is held still: perhaps its process has ended and a child has its file open. Such a
        // wake answers at once each time, so this wait is on no process
        woke = if woke {
            wake.wake(For::Files, within.min(LOOK_AGAIN));
            false
        } else {
            wake.wake(on(pid), within)
        };
    }
}

/// The wait before the next look at a lock or gate that no process's end will tell of. A lock (`flock`) that is
/// let go raises no event for a reader, so this look is a bounded wait; the `ensure`'s own deadline ends them.
const LOOK_AGAIN: Duration = Duration::from_millis(100);

/// The words for an update's lock that cannot be read, for E.
fn unread_lock(e: &io::Error) -> String {
    format!("the update's lock cannot be read, so no hub starts (an update may run): {e}")
}

/// Why an `ensure` starts no hub.
#[derive(Debug, PartialEq, Eq)]
enum Updating {
    /// An update ran still at the deadline: its pid, when its lock names one.
    Runs(Option<u32>),
    /// Whether an update runs cannot be read: what is wrong.
    Unread(String),
}

/// Wait until DEADLINE for the update that runs, then take its gate: LOOK is the lock's holder, GATE the gate taken shared
/// without a wait (none: an update holds it). No gate for the update's OWN `ensure`, and none where no update has ever
/// made the install's folder. NOW is the clock.
fn pass_update<G>(
    look: &mut dyn FnMut() -> io::Result<Holder>,
    gate: &mut dyn FnMut() -> io::Result<Option<G>>,
    own: Option<u32>,
    deadline: stund::real::Instant,
    now: &dyn Fn() -> stund::real::Instant,
    wake: &mut dyn Wake,
) -> Result<Option<G>, Updating> {
    loop {
        wait_update(look, own, deadline, now, wake)?;
        if own.is_some() {
            return Ok(None);
        }
        match gate() {
            Ok(Some(g)) => return Ok(Some(g)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => {
                return Err(Updating::Unread(format!(
                    "the update gate cannot be read: {e}"
                )));
            }
            // the update holds the gate only while it holds its lock: it began after the look at the lock, or is at its end
            Ok(None) => {
                let at = now();
                if at >= deadline {
                    return Err(Updating::Runs(None));
                }
                wake.wake(
                    For::Files,
                    deadline.saturating_duration_since(at).min(LOOK_AGAIN),
                );
            }
        }
    }
}

fn start_time_of(b: &saman::Blocking, pid: u32) -> Option<u64> {
    i32::try_from(pid)
        .ok()
        .and_then(|p| draugr::start_time(b, p).ok())
}

/// `stop`: the exit code (0 stopped or not running, 1 it would not stop).
pub fn stop(b: &saman::Blocking, env: &Env, timeout: Duration) -> i32 {
    let socket = paths::socket_path(b, env);
    let lock_path = paths::lock_path(&socket);
    match lock::holder(b, &lock_path) {
        // a refused directory says why itself
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            annall::err_line(&format!("drgnx stop: {e}"));
            1
        }
        Err(e) => {
            annall::err_line(&format!(
                "drgnx stop: cannot look at {}: {e}",
                lock_path.display()
            ));
            1
        }
        // nothing holds it: no signal at all, whatever pid a stale file names
        Ok(Holder::Nobody) => {
            annall::out_line("not running");
            0
        }
        Ok(Holder::Ratatoskr { pid, start, .. }) => {
            stop_ratatoskr(b, &socket, &lock_path, pid, start, timeout)
        }
    }
}

fn named(pid: Option<u32>) -> String {
    pid.map_or_else(String::new, |p| format!(" (pid {p})"))
}

fn stop_ratatoskr(
    b: &saman::Blocking,
    socket: &Path,
    lock_path: &Path,
    pid: Option<u32>,
    start: Option<u64>,
    timeout: Duration,
) -> i32 {
    // before the hub is asked: afterwards it can have ended
    let started = |p: u32| lock::alive(p).then(|| start_time_of(b, p)).flatten();
    let hub = Asked::of(pid, start, started);
    let mut ended = || {
        hub.as_ref().is_some_and(|hub| {
            hub.ended(started, &mut || {
                let ping = Duration::from_secs(1);
                client::ping(b, socket, ping).pid().is_some()
                    || crate::control::client::try_ask(b, socket, "ping", ping).is_some()
            })
        })
    };
    let unread = |e: &io::Error| {
        annall::err_line(&format!(
            "drgnx stop: whether the hub stopped is not known: {} cannot be read: {e}",
            lock_path.display()
        ));
        1
    };
    // armed before the hub is asked: its mark in the lock's file is then never missed
    let mut wake = OsWake::new(b, socket.parent().unwrap_or(Path::new("/")))
        .with_lock(lock_path.to_path_buf());
    annall::done(wake.arm(For::Files, Duration::ZERO), "arm the wait");
    // the control socket first: it answers when the hub's runtime is blocked, and its stop is forced after 10 s
    if crate::control::client::try_ask(b, socket, "stop", Duration::from_secs(2)).is_none() {
        let asked = Client::user_at(b, socket, Duration::from_secs(5))
            .and_then(|mut c| c.call("shutdown", json!({}), Duration::from_secs(5)));
        if let Err(e) = asked {
            annall::err_line(&format!(
                "drgnx stop: the hub did not take a shutdown ({e})"
            ));
        }
    }
    let mut look = || lock::holder(b, lock_path);
    match wait_stopped(&mut look, &mut ended, &lock::System, timeout, &mut wake) {
        Ok(()) => {
            annall::out_line(&format!("stopped Ratatoskr{}", named(pid)));
            return 0;
        }
        Err(Unstopped::Unread(e)) => return unread(&e),
        Err(Unstopped::Late) => {}
    }
    // the target is the process listening on the socket, never what the lock's text or a command line names
    let signalled = peer::listener_of(b, socket).and_then(|listener| {
        let p = lock::signal_target(pid, start, &listener, |p| start_time_of(b, p))?;
        listener
            .terminate()
            .map(|()| p)
            .map_err(|e| villa::Error::unavailable(format!("SIGTERM to pid {p} failed ({e})")))
    });
    match signalled {
        Ok(p) => match wait_stopped(&mut look, &mut ended, &lock::System, timeout, &mut wake) {
            Ok(()) => {
                annall::out_line(&format!("stopped Ratatoskr (pid {p}, by SIGTERM)"));
                0
            }
            Err(Unstopped::Unread(e)) => unread(&e),
            Err(Unstopped::Late) => {
                annall::err_line(&format!(
                    "drgnx stop: pid {p} did not stop within {} s",
                    timeout.as_secs()
                ));
                1
            }
        },
        Err(why) => {
            annall::err_line(&format!(
                "drgnx stop: the hub did not stop and {why}; signal it yourself{}",
                pid.map_or_else(String::new, |p| format!(": pid {p}"))
            ));
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What a detached child inherits stops at stderr: a descriptor the caller left inheritable (here a high one, so
    /// the child's own numbers cannot be mistaken for it) is not in the child's table.
    #[cfg(target_os = "linux")]
    #[test]
    fn a_detached_child_inherits_nothing_above_stderr() {
        saman::entry(|b| {
            let mut p = [0; 2];
            // SAFETY: pipe(2) fills the two integers; fcntl(2) and close(2) take descriptors this test owns.
            let leaked = unsafe {
                assert_eq!(libc::pipe(p.as_mut_ptr()), 0);
                let high = libc::fcntl(p[0], libc::F_DUPFD, 200);
                libc::close(p[0]);
                libc::close(p[1]);
                high
            };
            assert!(leaked >= 200);
            let spec = detached(Path::new("/bin/sh"), ["-c", "ls /proc/self/fd"]);
            let opts = draugr::Opts {
                stdout: draugr::Redirect::Pipe,
                ..quiet()
            };
            let out = draugr::spawn_direct(b, &spec, &opts)
                .unwrap()
                .wait_with_output()
                .unwrap();
            // SAFETY: closing the descriptor made above.
            unsafe { libc::close(leaked) };
            let seen: Vec<i32> = String::from_utf8_lossy(&out.stdout)
                .split_whitespace()
                .filter_map(|w| w.parse().ok())
                .collect();
            assert!(!seen.is_empty(), "the child listed nothing");
            assert!(
                !seen.contains(&leaked),
                "the child holds {leaked}: {seen:?}"
            );
        })
        .unwrap();
    }
    use std::cell::RefCell;

    fn env(vars: &[(&str, &str)]) -> Env {
        Env::new(vars, 1000)
    }

    fn after_setenv(args: &[OsString]) -> Vec<String> {
        args.iter()
            .filter_map(|a| a.to_str()?.strip_prefix("--setenv=").map(str::to_string))
            .collect()
    }

    #[test]
    fn systemd_run_argv_has_no_values() {
        // a data dir with `$HOME` and a space in it: A-42's class
        let e = env(&[
            ("DRGNX_DATA_DIR", "/srv/u/my data/$HOME/x"),
            (stig::HOME_VAR, "/srv/u"),
            ("TMPDIR", "/tmp/a b"),
            ("SSH_AUTH_SOCK", "/run/user/1000/ssh-agent.socket"),
        ]);
        let args = systemd_args(
            "ratatoskr-abcd1234",
            Path::new("/srv/r/drgnx"),
            &present(&e),
        );
        for n in after_setenv(&args) {
            assert!(
                !n.contains('=') && n.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'),
                "{n} is a name"
            );
        }
        for a in &args {
            let a = a.to_str().unwrap();
            assert!(
                !a.contains("my data")
                    && !a.contains("$HOME")
                    && !a.contains("ssh-agent")
                    && !a.contains("/tmp/a b"),
                "a value in argv: {a}"
            );
        }
        assert_eq!(args.last().unwrap(), "serve");
        assert_eq!(args[args.len() - 2], "/srv/r/drgnx");
    }

    #[test]
    fn systemd_run_argv_passes_tmpdir_and_home() {
        let e = env(&[(stig::HOME_VAR, "/srv/u"), ("TMPDIR", "/tmp/x")]);
        let names = after_setenv(&systemd_args("u", Path::new("/r"), &present(&e)));
        assert_eq!(names, vec![stig::HOME_VAR, "TMPDIR"]);
        // a name that is not set is not passed
        let none = after_setenv(&systemd_args("u", Path::new("/r"), &present(&env(&[]))));
        assert!(none.is_empty());
        // an empty value is not set either
        assert!(present(&env(&[(stig::HOME_VAR, "")])).is_empty());
    }

    #[test]
    fn every_supervisor_name_the_plan_lists_is_passed() {
        for n in [
            "DRGNX_DATA_DIR",
            "DRGNX_CONFIG_DIR",
            stig::SYSTEM_RUNTIME_VAR,
            stig::Xdg::State.var(),
            stig::Xdg::Data.var(),
            stig::Xdg::Config.var(),
            stig::Xdg::Cache.var(),
            stig::HOME_VAR,
            "TMPDIR",
            "TMP",
            "TEMP",
            "DRGNX_DIR",
            "DRGNX_RATATOSKR_LOG",
            "SSH_AUTH_SOCK",
            "CLAUDE_CONFIG_DIR",
            "TERM",
            "COLORTERM",
            "DISPLAY",
            "WAYLAND_DISPLAY",
        ] {
            assert!(SUPERVISOR_ENV.contains(&n), "{n}");
        }
        // no provider key is ever passed on
        assert!(SUPERVISOR_ENV.iter().all(|n| !n.contains("KEY")));
    }

    #[test]
    fn systemd_argv_prevents_restart_on_1_2_3() {
        let args: Vec<String> = systemd_args("u", Path::new("/r"), &[])
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert!(
            args.contains(&"RestartPreventExitStatus=1 2 3".to_string()),
            "{args:?}"
        );
        assert!(
            args.contains(&"RestartForceExitStatus=75".to_string()),
            "{args:?}"
        );
        assert!(args.contains(&"Restart=on-failure".to_string()));
        assert!(args.contains(&"KillMode=mixed".to_string()));
        assert!(args.contains(&"--unit=u".to_string()));
    }

    // the unit is `Type=notify` with a watchdog: the hub says when it is ready and the manager restarts a hub that hangs;
    // the exits that must never loop stay prevented
    #[test]
    fn systemd_argv_watches_the_hub() {
        let args: Vec<String> = systemd_args("u", Path::new("/r"), &[])
            .iter()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        for p in [
            "Type=notify",
            "NotifyAccess=main",
            "WatchdogSec=60",
            "TimeoutStartSec=60",
            "RestartPreventExitStatus=1 2 3",
        ] {
            assert!(args.contains(&p.to_string()), "{p} missing in {args:?}");
        }
    }

    #[test]
    fn launchd_plist_is_0600_and_names_the_label() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let file = dir.path().join("launchd.plist");
            let label = label("abcd1234");
            assert_eq!(label, "org.blackdragonfoundation.drgnx-hub-abcd1234");
            let text = launchd_plist(
                &label,
                Path::new("/srv/r/drgnx"),
                &[(stig::HOME_VAR.into(), "/srv/u & <x>".into())],
                Path::new("/s/launchd.log"),
            );
            write_private(b, &file, &text).unwrap();
            assert_eq!(
                eitri::fs::metadata(b, &file).unwrap().permissions().mode() & 0o777,
                0o600
            );
            let got = eitri::fs::read_to_string(b, &file).unwrap();
            assert!(
                got.contains(&format!("<key>Label</key><string>{label}</string>")),
                "{got}"
            );
            assert!(got.contains("<key>SuccessfulExit</key><false/>"));
            assert!(got.contains("<string>Background</string>"));
            // values are escaped
            assert!(got.contains("/srv/u &amp; &lt;x&gt;"), "{got}");
            // no temporary file is left
            assert_eq!(eitri::fs::read_dir(b, dir.path()).unwrap().count(), 1);
        })
        .unwrap();
    }

    #[test]
    fn launchd_plist_never_loops_on_exit_3() {
        let text = launchd_plist("l", Path::new("/r"), &[], Path::new("/log"));
        let args: Vec<&str> = text
            .split("<array>")
            .nth(1)
            .unwrap()
            .split("</array>")
            .next()
            .unwrap()
            .split("<string>")
            .skip(1)
            .map(|s| s.split("</string>").next().unwrap())
            .collect();
        assert_eq!(args, vec!["/r", "serve", "--supervisor", "launchd"]);
    }

    /// A `launchctl` that records its arguments and says which `print`s succeed.
    struct Stub {
        calls: RefCell<Vec<Vec<String>>>,
        loaded: bool,
        domain: bool,
    }

    impl Launchctl for Stub {
        fn ok(&self, _b: &saman::Blocking, args: &[&str]) -> bool {
            self.calls
                .borrow_mut()
                .push(args.iter().map(|a| a.to_string()).collect());
            match args {
                ["print", target] if target.matches('/').count() == 2 => self.loaded,
                ["print", _] => self.domain,
                _ => true,
            }
        }
    }

    #[test]
    fn a_loaded_label_is_kickstarted_not_bootstrapped() {
        saman::entry(|b| {
            let stub = Stub {
                calls: RefCell::new(vec![]),
                loaded: true,
                domain: true,
            };
            let r = launchd_start(b, &stub, 501, "L", Path::new("/p.plist"), false);
            assert_eq!(r, Ok(Launched::Started));
            let calls = stub.calls.borrow();
            assert!(
                calls
                    .iter()
                    .any(|c| c[0] == "kickstart" && c[1] == "gui/501/L"),
                "{calls:?}"
            );
            assert!(calls.iter().all(|c| c[0] != "bootstrap"), "{calls:?}");
            // loaded, but its plist changed: out and in again, never kickstarted with the old one
            let stub = Stub {
                calls: RefCell::new(vec![]),
                loaded: true,
                domain: true,
            };
            assert_eq!(
                launchd_start(b, &stub, 501, "L", Path::new("/p.plist"), true),
                Ok(Launched::Started)
            );
            let calls = stub.calls.borrow();
            let at = |verb: &str| calls.iter().position(|c| c[0] == verb);
            assert!(
                at("bootout").is_some_and(|b| calls[b] == ["bootout", "gui/501/L"]),
                "{calls:?}"
            );
            assert!(at("bootout") < at("bootstrap"), "{calls:?}");
            assert!(at("kickstart").is_none(), "{calls:?}");
            // not loaded: bootstrap into the domain with the plist
            let stub = Stub {
                calls: RefCell::new(vec![]),
                loaded: false,
                domain: true,
            };
            assert_eq!(
                launchd_start(b, &stub, 501, "L", Path::new("/p.plist"), true),
                Ok(Launched::Started)
            );
            let calls = stub.calls.borrow();
            assert!(
                calls
                    .iter()
                    .any(|c| c == &["bootstrap", "gui/501", "/p.plist"]),
                "{calls:?}"
            );
            // no gui domain (ssh): nothing is loaded, the caller detaches
            let stub = Stub {
                calls: RefCell::new(vec![]),
                loaded: false,
                domain: false,
            };
            assert_eq!(
                launchd_start(b, &stub, 501, "L", Path::new("/p"), true),
                Ok(Launched::NoDomain)
            );
            assert!(stub.calls.borrow().iter().all(|c| c[0] == "print"));
        })
        .unwrap();
    }

    /// A `systemd` whose `systemd-run` answers SAID in turn (then starts) and whose unit is in STATE.
    struct FakeSystemd {
        said: RefCell<Vec<&'static str>>,
        state: &'static str,
        runs: RefCell<usize>,
    }

    impl Systemd for FakeSystemd {
        fn run(
            &self,
            _b: &saman::Blocking,
            _args: &[OsString],
        ) -> villa::Result<Result<(), String>> {
            *self.runs.borrow_mut() += 1;
            let mut said = self.said.borrow_mut();
            if said.is_empty() {
                Ok(Ok(()))
            } else {
                Ok(Err(said.remove(0).to_string()))
            }
        }

        fn state(&self, _b: &saman::Blocking, _unit: &str) -> String {
            self.state.to_string()
        }
    }

    const EXISTS: &str =
        "Failed to start transient service unit: Unit ratatoskr-0a1b2c3d.service already exists.";

    fn later() -> stund::real::Instant {
        stund::real::instant() + Duration::from_secs(3600)
    }

    /// `ensure` right after `stop`: the stopped hub's unit is still ending when `systemd-run` runs, so it says the unit
    /// exists. That is not a racing `ensure`: the start waits for the unit to go and runs again (it started nothing, and
    /// a second `ensure` was needed).
    #[test]
    fn an_ending_unit_is_waited_for_and_started_again() {
        saman::entry(|b| {
            for state in ["deactivating", "inactive", "failed", ""] {
                let sd = FakeSystemd {
                    said: RefCell::new(vec![EXISTS, EXISTS]),
                    state,
                    runs: RefCell::new(0),
                };
                let mut rec = Rec::default();
                let r = systemd_start(b, &sd, "ratatoskr-0a1b2c3d", &[], later(), &mut rec, || {
                    false
                });
                assert_eq!(r, Ok(()), "{state}");
                assert_eq!(*sd.runs.borrow(), 3, "{state}: started again");
                assert_eq!(rec.1, ["ratatoskr-0a1b2c3d"], "{state}: one wait");
            }
            // past the deadline it says so, never a start it did not make
            let sd = FakeSystemd {
                said: RefCell::new(vec![EXISTS, EXISTS, EXISTS]),
                state: "deactivating",
                runs: RefCell::new(0),
            };
            let r = systemd_start(
                b,
                &sd,
                "ratatoskr-0a1b2c3d",
                &[],
                stund::real::instant(),
                &mut Rec::default(),
                || false,
            );
            assert!(
                r.as_ref().is_err_and(|e| e.to_string().contains("still")),
                "{r:?}"
            );
        })
        .unwrap();
    }

    /// A unit that runs when `systemd-run` says it exists and whose hub answers is a racing `ensure`'s: it is not
    /// started twice.
    #[test]
    fn an_answering_unit_is_a_racing_ensures() {
        saman::entry(|b| {
            for state in ["active", "activating", "reloading"] {
                let sd = FakeSystemd {
                    said: RefCell::new(vec![EXISTS]),
                    state,
                    runs: RefCell::new(0),
                };
                assert_eq!(
                    systemd_start(
                        b,
                        &sd,
                        "ratatoskr-0a1b2c3d",
                        &[],
                        later(),
                        &mut Rec::default(),
                        || true
                    ),
                    Ok(())
                );
                assert_eq!(*sd.runs.borrow(), 1, "{state}");
            }
        })
        .unwrap();
    }

    /// `ensure` right after `stop`: the old hub let go of its lock but its process still ends, so its unit reads
    /// `active` and no hub answers. That is not a start: the unit is waited for, then `systemd-run` runs again.
    #[test]
    fn an_active_unit_without_an_answering_hub_is_started_again() {
        saman::entry(|b| {
            for state in ["active", "activating", "reloading"] {
                let sd = FakeSystemd {
                    said: RefCell::new(vec![EXISTS, EXISTS]),
                    state,
                    runs: RefCell::new(0),
                };
                let mut rec = Rec::default();
                let r = systemd_start(b, &sd, "ratatoskr-0a1b2c3d", &[], later(), &mut rec, || {
                    false
                });
                assert_eq!(r, Ok(()), "{state}");
                assert_eq!(*sd.runs.borrow(), 3, "{state}: started again");
                assert_eq!(
                    (rec.0, rec.1),
                    (vec![], vec!["ratatoskr-0a1b2c3d".to_string()]),
                    "{state}: one wait, on the unit's end"
                );
            }
        })
        .unwrap();
    }

    /// A unit that stays and never answers ends the wait at the deadline with an error that names what `systemd-run`
    /// said and the unit's state.
    #[test]
    fn a_unit_that_never_answers_is_named_at_the_deadline() {
        saman::entry(|b| {
            let sd = FakeSystemd {
                said: RefCell::new(vec![EXISTS, EXISTS]),
                state: "active",
                runs: RefCell::new(0),
            };
            let r = systemd_start(
                b,
                &sd,
                "ratatoskr-0a1b2c3d",
                &[],
                stund::real::instant(),
                &mut Rec::default(),
                || false,
            );
            let text = r
                .as_ref()
                .map_or_else(|e| e.to_string(), |()| String::new());
            assert!(
                text.contains("already exists") && text.contains("active"),
                "{r:?}"
            );
        })
        .unwrap();
    }

    /// Processes that stay alive for N looks.
    struct Dies(RefCell<u32>);

    impl Procs for Dies {
        fn alive(&self, _pid: u32) -> bool {
            let mut n = self.0.borrow_mut();
            *n = n.saturating_sub(1);
            *n > 0
        }
    }

    /// A wake that waits for nothing and says what each wake was for: the process (none: the hub's files), or the unit.
    #[derive(Default)]
    struct Rec(Vec<Option<u32>>, Vec<String>);

    impl Wake for Rec {
        fn wake(&mut self, what: For<'_>, _within: Duration) -> bool {
            match what {
                For::End(pid) => self.0.push(Some(pid)),
                For::Files => self.0.push(None),
                For::Unit(unit) => self.1.push(unit.to_owned()),
            }
            false
        }

        fn arm(&mut self, _what: For<'_>, _within: Duration) -> villa::Result<()> {
            Ok(())
        }
    }

    /// The last hub's unit, which ends once while the start waits. Its end is a word only for who asked for it before its
    /// last look.
    #[derive(Default)]
    struct OldUnit {
        ended: std::cell::Cell<bool>,
        heard: std::cell::Cell<bool>,
        /// The unit's end was heard when `systemd-run` ran last.
        looked_hearing: std::cell::Cell<bool>,
        /// A wait went to its bound.
        slept: std::cell::Cell<bool>,
    }

    impl Systemd for &OldUnit {
        fn run(
            &self,
            _b: &saman::Blocking,
            _args: &[OsString],
        ) -> villa::Result<Result<(), String>> {
            self.looked_hearing.set(self.heard.get());
            Ok(if self.ended.get() {
                Ok(())
            } else {
                Err(EXISTS.into())
            })
        }

        fn state(&self, _b: &saman::Blocking, _unit: &str) -> String {
            "deactivating".into()
        }
    }

    impl Wake for &OldUnit {
        fn arm(&mut self, what: For<'_>, _within: Duration) -> villa::Result<()> {
            if let For::Unit(_) = what {
                self.heard.set(true);
            }
            Ok(())
        }

        fn wake(&mut self, what: For<'_>, _within: Duration) -> bool {
            // the unit ends in any case while the wait stands
            self.ended.set(true);
            let word = matches!(what, For::Unit(_)) && self.looked_hearing.get();
            if !word {
                self.slept.set(true);
            }
            word
        }
    }

    // [D] pure (an install of 2026-12-27: `hub-start` took 60.2 s): the unit of the last hub is still there at the
    // start. Its end is heard before the look that the wait follows, and the start comes at that word, not at the bound
    #[test]
    fn a_start_waits_for_the_end_of_the_last_hubs_unit() {
        saman::entry(|b| {
            let old = OldUnit::default();
            let r = systemd_start(
                b,
                &&old,
                "ratatoskr-0a1b2c3d",
                &[],
                later(),
                &mut &old,
                || false,
            );
            assert_eq!(r, Ok(()));
            assert!(!old.slept.get(), "the wait went to its bound");
            // a start that meets no unit asks for nothing
            let none = OldUnit::default();
            none.ended.set(true);
            let r = systemd_start(
                b,
                &&none,
                "ratatoskr-0a1b2c3d",
                &[],
                later(),
                &mut &none,
                || false,
            );
            assert_eq!(r, Ok(()));
            assert!(!none.heard.get(), "it asked for the end of a unit");
        })
        .unwrap();
    }

    /// A wake that has no event for a unit. It keeps whether each wait was for the files, and the lines said; a wait takes
    /// its whole bound when SLEEPS.
    #[derive(Default)]
    struct Deaf {
        files: Vec<bool>,
        said: Vec<String>,
        sleeps: bool,
    }

    impl Wake for Deaf {
        fn wake(&mut self, what: For<'_>, within: Duration) -> bool {
            self.files.push(what == For::Files);
            if self.sleeps {
                stund::real::sleep_blocking(within);
            }
            false
        }

        fn say(&mut self, line: &str) {
            self.said.push(line.to_owned());
        }
    }

    // [D] pure: where nothing tells of the unit's end (no bus of the user's answers), a start that worked before is not
    // refused: it says so, waits on the hub's files and runs `systemd-run` again
    #[test]
    fn a_start_is_not_refused_where_nothing_tells_of_the_units_end() {
        saman::entry(|b| {
            let start = |said: Vec<&'static str>, deadline, deaf: &mut Deaf| {
                let sd = FakeSystemd {
                    said: RefCell::new(said),
                    state: "active",
                    runs: RefCell::new(0),
                };
                systemd_start(b, &sd, "ratatoskr-0a1b2c3d", &[], deadline, deaf, || false)
            };
            let deaf_words = "no event tells here";
            // no unit is met, or it ends before the second look: no wait
            let mut deaf = Deaf::default();
            assert_eq!(start(vec![], later(), &mut deaf), Ok(()));
            assert_eq!(start(vec![EXISTS], later(), &mut deaf), Ok(()));
            assert!(deaf.files.is_empty(), "it waited");
            // the unit is there still: a wait on the files, and the start comes after it
            let mut deaf = Deaf::default();
            assert_eq!(start(vec![EXISTS, EXISTS], later(), &mut deaf), Ok(()));
            assert_eq!(deaf.files, [true]);
            let told = deaf.said.iter().filter(|l| l.contains(deaf_words)).count();
            assert_eq!(told, 1, "{:?}", deaf.said);
            // the unit goes only at the deadline: one try more there
            let mut deaf = Deaf {
                sleeps: true,
                ..Deaf::default()
            };
            let soon = || stund::real::instant() + Duration::from_secs(1);
            assert_eq!(start(vec![EXISTS, EXISTS], soon(), &mut deaf), Ok(()));
            // it stays: the error says why nothing was heard
            let e = start(vec![EXISTS; 3], soon(), &mut deaf).unwrap_err();
            assert_eq!(e.kind(), villa::Kind::Timeout, "{e}");
            assert!(
                e.message().contains("still there") && e.message().contains(deaf_words),
                "{e}"
            );
        })
        .unwrap();
    }

    /// Nobody whom the lock names is here.
    fn not_here() -> Dies {
        Dies(RefCell::new(1))
    }

    // [D] pure: a hub has taken the lock and, on a loaded machine, has not written its pid for a long time, or it runs in
    // another container: the pid in the file names nobody here. Nothing calls that hub ended, and `ensure` uses it when it
    // answers
    #[test]
    fn a_holder_whose_pid_names_nobody_here_is_waited_for() {
        let mut asked = 0;
        let r = ending(
            &mut looks(vec![hub(false)]),
            &mut || {
                asked += 1;
                asked > 20
            },
            &not_here(),
            later(),
            &mut Rec::default(),
        );
        assert_eq!(r, Ok(Clear::Serving));
        // when the time is up first, the words are what was seen: nothing says that a hub ended
        let r = ending(
            &mut looks(vec![hub(false)]),
            &mut || false,
            &not_here(),
            stund::real::instant(),
            &mut Rec::default(),
        );
        assert_eq!(r, Err(Held::Nameless(7)));
    }

    // [D] pure: the same hub is asked to stop. It is stopped at its mark, not before: that its pid names nobody here, or
    // another process, is no word on it
    #[test]
    fn a_hub_whose_pid_names_nobody_here_is_stopped_at_its_mark() {
        assert!(Asked::of(Some(7), Some(1), |_| None).is_none());
        assert!(Asked::of(Some(7), Some(1), |_| Some(2)).is_none());
        let mut looked = 0;
        let r = wait_stopped(
            &mut || {
                looked += 1;
                hub(looked > 20)
            },
            &mut || false,
            &not_here(),
            Duration::from_secs(600),
            &mut Rec::default(),
        );
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(looked, 21, "it is called stopped while it serves");
    }

    // [D] pure: the hub that was asked is known by its pid and start time. It has ended when that process has; a hub that
    // answers is never called ended
    #[test]
    fn the_hub_that_was_asked_has_ended_when_its_process_has_and_nothing_answers() {
        let hub = Asked::of(Some(7), Some(1), |_| Some(1)).unwrap();
        assert!(!hub.ended(|_| Some(1), &mut || false), "it runs");
        assert!(hub.ended(|_| None, &mut || false));
        assert!(
            hub.ended(|_| Some(2), &mut || false),
            "the pid is another's"
        );
        assert!(!hub.ended(|_| None, &mut || true), "a hub answers");
    }

    // [D] pure: a program that the ended hub started holds the lock. `stop` knows that the hub ended and says so at once
    #[test]
    fn a_hub_that_ended_is_stopped_though_its_child_holds_the_lock() {
        let mut rec = Rec::default();
        let r = wait_stopped(
            &mut looks(vec![hub(false)]),
            &mut || true,
            &not_here(),
            Duration::from_secs(600),
            &mut rec,
        );
        assert!(r.is_ok(), "{r:?}");
        assert!(rec.0.is_empty(), "it waited");
    }

    // [D] pure: a lock that cannot be read says nothing of the hub, so `stop` does not call it stopped
    #[test]
    fn a_lock_that_cannot_be_read_is_not_a_stopped_hub() {
        let r = wait_stopped(
            &mut looks(vec![
                hub(false),
                Err(io::Error::from(io::ErrorKind::PermissionDenied)),
            ]),
            &mut || false,
            &Dies(RefCell::new(u32::MAX)),
            Duration::from_secs(600),
            &mut Rec::default(),
        );
        assert!(
            matches!(&r, Err(Unstopped::Unread(e)) if e.kind() == io::ErrorKind::PermissionDenied),
            "{r:?}"
        );
    }

    /// A wake that says whether each wait was for the files, and whether it was a short one; the first has a word.
    #[derive(Default)]
    struct Waits(Vec<(bool, bool)>);

    impl Wake for Waits {
        fn wake(&mut self, what: For<'_>, within: Duration) -> bool {
            self.0.push((what == For::Files, within <= LOOK_AGAIN));
            self.0.len() == 1
        }
    }

    // [D] pure: the wait for a program that holds the lock for an ended hub is one for the files, where its close of the
    // lock's file is a word: no look after look. The lock is free a moment after that word, so one short wait follows it
    #[cfg(target_os = "linux")]
    #[test]
    fn the_lock_of_an_ended_hubs_child_is_waited_for_without_a_spin() {
        let mut waits = Waits::default();
        let r = ending(
            &mut looks(vec![hub(false), hub(false), hub(false), Ok(Holder::Nobody)]),
            &mut || false,
            &not_here(),
            later(),
            &mut waits,
        );
        assert_eq!(r, Ok(Clear::Free));
        assert_eq!(waits.0, [(true, false), (true, true), (true, false)]);
    }

    // [D] pure: the pid in the lock is alive and is not the holder's (its number is used again, or the holder is in another
    // container). The word of the close is followed by one short wait here too, not by one to the deadline
    #[test]
    fn a_word_is_followed_by_a_short_wait_when_the_pid_is_alive_too() {
        let mut waits = Waits::default();
        let r = ending(
            &mut looks(vec![hub(false), hub(false), hub(false), Ok(Holder::Nobody)]),
            &mut || false,
            &Dies(RefCell::new(u32::MAX)),
            later(),
            &mut waits,
        );
        assert_eq!(r, Ok(Clear::Free));
        assert_eq!(waits.0, [(false, false), (false, true), (false, false)]);
    }

    /// The stopped hub released its lock before its process ended (its unit still runs it): `ensure` waits for the
    /// process, and says when it is still there at the deadline.
    #[test]
    fn ensure_waits_for_the_stopped_hubs_process() {
        let mut rec = Rec::default();
        assert!(wait_exit(&Dies(RefCell::new(3)), 7, later(), &mut rec).is_ok());
        assert_eq!(
            rec.0,
            [Some(7), Some(7)],
            "it woke on the process until it was gone"
        );
        assert!(
            wait_exit(
                &Dies(RefCell::new(u32::MAX)),
                7,
                stund::real::instant(),
                &mut Rec::default()
            )
            .is_err()
        );
    }

    /// The lock's looks, in turn (the last one repeats): what `ending` is given in place of the real lock.
    fn looks(seq: Vec<io::Result<Holder>>) -> impl FnMut() -> io::Result<Holder> {
        let mut seq = seq.into_iter().collect::<std::collections::VecDeque<_>>();
        move || match seq.len() {
            1 => match &seq[0] {
                Ok(h) => Ok(h.clone()),
                Err(e) => Err(io::Error::from(e.kind())),
            },
            _ => seq.pop_front().expect("a look"),
        }
    }

    fn hub(stopping: bool) -> io::Result<Holder> {
        Ok(Holder::Ratatoskr {
            pid: Some(7),
            start: Some(1),
            stopping,
        })
    }

    /// A lock that does not read, or one a hub holds without answering, is no reason to start a second hub: `ending`
    /// waits for a hub that ends, and says what held the lock when the deadline came first. No event tells that a lock can
    /// be read again, so that one is named at once.
    #[test]
    fn only_a_free_lock_lets_a_hub_start() {
        let here = Dies(RefCell::new(u32::MAX));
        let mut rec = Rec::default();
        // a hub that ends, then nobody, and its process ends last: free; each wait watches the hub's process
        let cleared = ending(
            &mut looks(vec![hub(true), Ok(Holder::Nobody)]),
            &mut || false,
            &Dies(RefCell::new(3)),
            later(),
            &mut rec,
        );
        assert_eq!(cleared, Ok(Clear::Free));
        assert_eq!(rec.0, [Some(7), Some(7)], "it woke on the hub");
        let now = stund::real::instant();
        let mut rec = Rec::default();
        let mut looked = 0;
        let unreadable = ending(
            &mut || {
                looked += 1;
                assert!(looked < 100, "it looks again and again");
                Err(io::Error::from(io::ErrorKind::PermissionDenied))
            },
            &mut || false,
            &here,
            later(),
            &mut rec,
        );
        assert_eq!(
            unreadable,
            Err(Held::Unreadable(io::ErrorKind::PermissionDenied))
        );
        assert!(rec.0.is_empty(), "it waited for nothing");
        // a hub that holds the lock and does not answer is not free; one that answers is the hub to use
        assert_eq!(
            ending(
                &mut looks(vec![hub(false)]),
                &mut || false,
                &here,
                now,
                &mut Rec::default()
            ),
            Err(Held::NotServing(Some(7)))
        );
        assert_eq!(
            ending(
                &mut looks(vec![hub(false)]),
                &mut || true,
                &here,
                later(),
                &mut Rec::default()
            ),
            Ok(Clear::Serving)
        );
        assert_eq!(
            ending(
                &mut looks(vec![hub(true)]),
                &mut || false,
                &here,
                now,
                &mut Rec::default()
            ),
            Err(Held::Ending(Some(7)))
        );
    }

    #[test]
    fn the_hash_is_the_sockets_and_none_means_no_supervisor() {
        saman::entry(|b| {
            assert_eq!(
                hash(Path::new("/run/u/drgnx/hub-0a1b2c3d.sock")),
                "0a1b2c3d"
            );
            assert_eq!(unit_name("0a1b2c3d"), "drgnx-hub-0a1b2c3d");
            assert_eq!(
                choose(b, &env(&[("RATATOSKR_SUPERVISOR", "none")])),
                Mode::SelfDetach(None)
            );
        })
        .unwrap();
    }

    /// The update's lock, as a client looks at it (the update lock file holds the same text as the hub's lock).
    fn update_holds(pid: u32) -> io::Result<Holder> {
        Ok(Holder::Ratatoskr {
            pid: Some(pid),
            start: Some(1),
            stopping: false,
        })
    }

    // [D] pure (the update race of 2026-12-14: a client that lost its hub between the update's stop and its start ran its
    // own `ensure` and started the old build): an `ensure` that finds the update lock held waits for its release, by
    // looking again, and starts nothing before
    #[test]
    fn an_ensure_waits_for_a_running_update_to_end() {
        let mut rec = Rec::default();
        let r = wait_update(
            &mut looks(vec![update_holds(9), update_holds(9), Ok(Holder::Nobody)]),
            None,
            later(),
            &stund::real::instant,
            &mut rec,
        );
        assert_eq!(r, Ok(()));
        assert_eq!(
            rec.0,
            [Some(9), Some(9)],
            "it woke on the update's process until it had ended"
        );
    }

    // [D] pure: an update that does not end in the time of the `ensure` is named, by its pid; no hub starts under it
    #[test]
    fn an_update_that_does_not_end_in_time_is_named() {
        let r = wait_update(
            &mut looks(vec![update_holds(9)]),
            None,
            stund::real::instant(),
            &stund::real::instant,
            &mut Rec::default(),
        );
        assert_eq!(r, Err(Updating::Runs(Some(9))));
    }

    // [D] pure: the `ensure` that the update runs itself (it says its pid) never waits for the update
    #[test]
    fn the_update_own_ensure_does_not_wait() {
        let mut rec = Rec::default();
        let own = wait_update(
            &mut looks(vec![update_holds(9)]),
            Some(9),
            stund::real::instant(),
            &stund::real::instant,
            &mut rec,
        );
        assert_eq!(own, Ok(()));
        assert!(rec.0.is_empty());
    }

    // [D] pure (the fleet's update row of 2026-12-23): a lock that does not read says nothing of an update, so no hub
    // starts beside one: the `ensure` ends at once, with the reason, and asks no gate
    #[test]
    fn an_unreadable_update_lock_ends_the_ensure_with_its_own_words() {
        let mut rec = Rec::default();
        let mut gates = 0;
        let r = pass_update(
            &mut looks(vec![Err(io::Error::from(io::ErrorKind::PermissionDenied))]),
            &mut || {
                gates += 1;
                Ok(Some(()))
            },
            None,
            later(),
            &stund::real::instant,
            &mut rec,
        );
        assert!(
            matches!(&r, Err(Updating::Unread(why)) if why.contains("the update's lock cannot be read")),
            "{r:?}"
        );
        assert_eq!(gates, 0);
        assert!(rec.0.is_empty(), "it waited for nothing");
    }

    /// A clock that only the wake moves, by the time each wake was given.
    struct Moves<'a>(&'a std::cell::Cell<Duration>);

    impl Wake for Moves<'_> {
        fn wake(&mut self, _what: For<'_>, within: Duration) -> bool {
            self.0.set(self.0.get() + within);
            false
        }
    }

    /// The wake of a process that has ended: each wake on it answers at once, and only a wake on no process waits.
    struct Ended<'a>(Moves<'a>);

    impl Wake for Ended<'_> {
        fn wake(&mut self, what: For<'_>, within: Duration) -> bool {
            matches!(what, For::End(_)) || self.0.wake(what, within)
        }
    }

    // [D] pure: a lock that is held still after the process it names has ended (a child has its file open) is looked at with
    // a wait between the looks too
    #[test]
    fn a_lock_whose_process_has_ended_is_not_looked_at_without_a_wait() {
        let at = std::cell::Cell::new(Duration::ZERO);
        let start = stund::real::instant();
        let mut looks_at_lock = 0;
        let r = wait_update(
            &mut || {
                looks_at_lock += 1;
                assert!(looks_at_lock < 1000, "it looks again with no wait");
                update_holds(9)
            },
            None,
            start + Duration::from_secs(10),
            &|| start + at.get(),
            &mut Ended(Moves(&at)),
        );
        assert_eq!(r, Err(Updating::Runs(Some(9))));
    }

    // [D] pure (the same row: an `ensure` used a whole core for 280 s): a gate that is taken while nobody holds the lock is
    // looked at with a wait between the looks. In 10 s of the test's clock that is a number of looks, not a loop
    #[test]
    fn a_taken_gate_is_not_looked_at_without_a_wait() {
        let at = std::cell::Cell::new(Duration::ZERO);
        let start = stund::real::instant();
        let mut looks_at_gate = 0;
        let r = pass_update(
            &mut looks(vec![Ok(Holder::Nobody)]),
            &mut || {
                looks_at_gate += 1;
                assert!(looks_at_gate < 1000, "it looks again with no wait");
                Ok(None::<()>)
            },
            None,
            start + Duration::from_secs(10),
            &|| start + at.get(),
            &mut Moves(&at),
        );
        assert_eq!(r, Err(Updating::Runs(None)));
        assert!(looks_at_gate >= 2, "it looked again: {looks_at_gate}");
        assert_eq!(at.get(), Duration::from_secs(10), "to its deadline");
    }

    // [D] pure (the idle-minute rule): `stop` waits for the hub to let go of its lock by waking on the hub's process, and the
    // time it was given ends the wait
    #[test]
    fn stop_wakes_on_the_hubs_process_until_the_lock_is_let_go() {
        let mut rec = Rec::default();
        let r = wait_stopped(
            &mut looks(vec![hub(false), hub(false), Ok(Holder::Nobody)]),
            &mut || false,
            &Dies(RefCell::new(u32::MAX)),
            Duration::from_secs(600),
            &mut rec,
        );
        assert!(r.is_ok(), "{r:?}");
        assert_eq!(rec.0, [Some(7), Some(7)]);
        // a hub that marks its lock stopping serves no more: that is stopped
        let r = wait_stopped(
            &mut looks(vec![hub(true)]),
            &mut || false,
            &Dies(RefCell::new(u32::MAX)),
            Duration::from_secs(600),
            &mut Rec::default(),
        );
        assert!(r.is_ok(), "{r:?}");
        assert!(
            wait_stopped(
                &mut looks(vec![hub(false)]),
                &mut || false,
                &Dies(RefCell::new(u32::MAX)),
                Duration::ZERO,
                &mut Rec::default()
            )
            .is_err()
        );
    }

    /// A `/bin/sh -c SCRIPT ARG` of ours, its output on `/dev/null`: the process a wake watches.
    #[cfg(target_os = "linux")]
    fn sh(b: &saman::Blocking, script: &str, arg: &str) -> draugr::StdChild {
        draugr::spawn_direct(
            b,
            &detached(Path::new("/bin/sh"), ["-c", script, arg]),
            &quiet(),
        )
        .unwrap()
    }

    // [D] (the 50 ms poll): the OS wake returns for the end of the process it watches, whatever the bound, and for nothing
    // else before the bound
    #[cfg(target_os = "linux")]
    #[test]
    fn the_os_wake_returns_at_the_end_of_the_process_and_at_the_bound_otherwise() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut wake = OsWake::new(b, dir.path());
            wake.arm(For::Files, Duration::ZERO).unwrap();
            let mut child = sh(b, "exit 0", "x");
            assert!(
                wake.wake(For::End(child.id()), Duration::from_secs(10)),
                "the process ended: that is the word"
            );
            child.wait().unwrap();
            let mut long = sh(b, "sleep 600", "x");
            assert!(
                !wake.wake(For::End(long.id()), Duration::from_millis(30)),
                "nothing happened: the bound"
            );
            long.kill().unwrap();
            long.wait().unwrap();
        })
        .unwrap();
    }

    // [D] (the 50 ms poll): a file made in the socket's folder wakes the wait (a hub's socket appearing)
    #[cfg(target_os = "linux")]
    #[test]
    fn the_os_wake_returns_when_a_file_is_made_in_the_sockets_folder() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut wake = OsWake::new(b, dir.path());
            wake.arm(For::Files, Duration::ZERO).unwrap();
            // a child that goes on making files, so one is made after the watch is set, whenever that is
            let mut maker = sh(
                b,
                "i=0; while :; do i=$((i+1)); : > \"$0/f$i\"; done",
                dir.path().to_str().unwrap(),
            );
            let woke = wake.wake(For::Files, Duration::from_secs(10));
            maker.kill().unwrap();
            maker.wait().unwrap();
            assert!(woke, "a file was made in the folder");
        })
        .unwrap();
    }

    // [D] a file made in the folder AFTER the wake is armed and BEFORE the wait looks again (the gap of a look: a hub's
    // socket made while the wait pings) is kept: the next wake returns for it at once, not at its bound
    #[cfg(target_os = "linux")]
    #[test]
    fn an_event_in_the_gap_between_a_look_and_the_wait_is_kept() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let log = tempfile::tempdir().unwrap();
            let mut wake = OsWake::new(b, dir.path()).with_log(log.path().to_path_buf());
            wake.arm(For::Files, Duration::ZERO).unwrap();
            // the gap: the look (a failed ping) is over, the hub's socket is made, the wait has not begun
            eitri::fs::write(b, dir.path().join("hub.sock"), "").unwrap();
            let t = stund::real::instant();
            let woke = wake.wake(For::Files, Duration::from_secs(2));
            assert!(
                woke,
                "the event of the gap was lost: the wait ran to its bound"
            );
            assert!(t.elapsed() < Duration::from_secs(1), "{:?}", t.elapsed());
            // a write to the hub's log file in the gap is kept the same way
            let file = log.path().join("hub-2026-12-19.jsonl");
            eitri::fs::write(b, &file, "").unwrap();
            let mut wake = OsWake::new(b, dir.path()).with_log(log.path().to_path_buf());
            wake.arm(For::Files, Duration::ZERO).unwrap();
            eitri::fs::write(b, &file, "start: x\n").unwrap();
            assert!(
                wake.wake(For::Files, Duration::from_secs(2)),
                "a log line in the gap was lost"
            );
        })
        .unwrap();
    }

    // [D] the lock's file names a live process that is not the holder (the holder before): the write of the new holder's
    // pid, or of the mark of a hub that stops, wakes the wait, which else goes to its bound
    #[cfg(target_os = "linux")]
    #[test]
    fn a_write_into_the_locks_file_wakes_a_wait_on_the_process_it_named() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            // a folder of its own: only the watch of the file can hear the write
            let beside = tempfile::tempdir().unwrap();
            let lock = beside.path().join("hub.sock.lock");
            let mut long = sh(b, "sleep 600", "x");
            let named = format!("{} 1\n", long.id());
            eitri::fs::write(b, &lock, &named).unwrap();
            let mut wake = OsWake::new(b, dir.path()).with_lock(lock.clone());
            wake.arm(For::Files, Duration::ZERO).unwrap();
            let _held = lock::acquire(b, &lock).unwrap();
            let woke = wake.wake(For::End(long.id()), Duration::from_secs(2));
            long.kill().unwrap();
            long.wait().unwrap();
            assert!(woke, "the write was not heard: the wait ran to its bound");
        })
        .unwrap();
    }

    // [D] the hub's socket is made after a look and before the wait on the hub's process begins: the word is kept when the
    // wait turns to that process
    #[cfg(target_os = "linux")]
    #[test]
    fn a_word_of_the_files_is_kept_when_the_wait_turns_to_a_process() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut wake = OsWake::new(b, dir.path());
            wake.arm(For::Files, Duration::ZERO).unwrap();
            let mut long = sh(b, "sleep 600", "x");
            eitri::fs::write(b, dir.path().join("hub.sock"), "").unwrap();
            let woke = wake.wake(For::End(long.id()), Duration::from_secs(2));
            long.kill().unwrap();
            long.wait().unwrap();
            assert!(woke, "the word was lost: the wait ran to its bound");
        })
        .unwrap();
    }

    // [D] a wait on something that was not heard yet returns at once, so that the caller looks again: what came before the
    // watch was set is seen by that look
    #[cfg(target_os = "linux")]
    #[test]
    fn a_wait_that_was_not_armed_looks_again_first() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let mut wake = OsWake::new(b, dir.path());
            assert!(wake.wake(For::Files, Duration::from_secs(2)));
            assert!(!wake.wake(For::Files, Duration::from_millis(30)));
        })
        .unwrap();
    }

    // [D] the lines on the waits: the wakes of one wait are one line with their number, and when there is too much text the
    // newest lines stay, which tell the cause
    #[test]
    fn the_newest_lines_on_the_waits_are_kept() {
        let at = Duration::from_millis;
        let texts = |said: &Said| said.0.iter().map(Line::text).collect::<Vec<_>>();
        let mut said = Said::default();
        said.line(at(1), "the unit still exists");
        for i in 0..1000 {
            said.woke(For::Files, at(10 + i), at(11 + i), "an event came");
            said.woke(For::End(7), at(10 + i), at(11 + i), "the process had ended");
        }
        assert_eq!(
            texts(&said),
            [
                "ensure wait: +0.001 s the unit still exists",
                "ensure wait: +0.010 s to +1.010 s, Files, 1000 wakes, the last: an event came",
                "ensure wait: +0.010 s to +1.010 s, End(7), 1000 wakes, the last: the process had ended",
            ]
        );
        for i in 0..1000 {
            said.line(at(i), "again");
        }
        said.line(at(5000), "the cause");
        let kept = texts(&said);
        assert_eq!(kept.last().unwrap(), "ensure wait: +5.000 s the cause");
        assert!(kept.iter().map(String::len).sum::<usize>() <= SAID_MOST);
        assert!(kept.len() > 20, "{}", kept.len());
    }

    // [D] (the fleet's first install, 2026-12-23: the first `ensure` slept its whole 30 s): on a machine where no hub ran
    // yet the socket's folder and the log's folder are not there; the wake of an `ensure` makes them, private, so that the
    // socket and the log lines of the hub it starts wake it. A folder that is there keeps its mode
    #[cfg(target_os = "linux")]
    #[test]
    fn the_first_ensure_wakes_for_a_hub_whose_folders_were_not_there() {
        use std::os::unix::fs::PermissionsExt;
        saman::entry(|b| {
            let root = tempfile::tempdir().unwrap();
            let (run, log) = (root.path().join("run"), root.path().join("state/hub/log"));
            let mode = |dir: &Path| {
                eitri::fs::metadata(b, dir)
                    .map(|m| m.permissions().mode() & 0o777)
                    .ok()
            };
            // what the hub makes itself when it starts, while the `ensure` waits
            let made = |file: PathBuf| {
                eitri::fs::create_dir_all(b, file.parent().unwrap()).unwrap();
                eitri::fs::write(b, file, "").unwrap();
            };
            let mut wake = ensure_wake(b, &run.join("hub.sock"), log.clone());
            wake.arm(For::Files, Duration::ZERO).unwrap();
            made(run.join("hub.sock"));
            assert!(
                wake.wake(For::Files, Duration::from_secs(2)),
                "the socket was not seen: the wait ran to its bound"
            );
            made(log.join("hub-2026-12-23.jsonl"));
            assert!(
                wake.wake(For::Files, Duration::from_secs(2)),
                "the log was not seen: the wait ran to its bound"
            );
            assert_eq!((mode(&run), mode(&log)), (Some(0o700), Some(0o700)));

            let open = root.path().join("open");
            eitri::fs::create_dir_all(b, &open).unwrap();
            let before = mode(&open);
            ensure_wake(b, &open.join("hub.sock"), log.clone());
            assert_eq!(mode(&open), before, "a folder that was there is changed");
        })
        .unwrap();
    }

    // [D] pure (the same race): the hub that `ensure` starts runs the install's stable path, never the version folder of
    // the client that asked (a bridge or a `jobs check` started from `versions/ID/bin/drgnx`): after a swap that folder
    // is another build than `current`
    #[test]
    fn a_hub_is_started_at_the_stable_path_whatever_binary_asked() {
        saman::entry(|b| {
            let dir = tempfile::tempdir().unwrap();
            let data = dir.path().join("data");
            let e = env(&[("DRGNX_DATA_DIR", data.to_str().unwrap())]);
            let stable = paths::data_dir(&e).join("bin").join("drgnx");
            let client = paths::data_dir(&e).join("versions/old/bin/drgnx");
            // no install: the binary that runs is the one that starts
            assert_eq!(unit_exe(b, &e, &client), client);
            eitri::fs::create_dir_all(b, stable.parent().unwrap()).unwrap();
            eitri::fs::write(b, &stable, "hub").unwrap();
            assert_eq!(unit_exe(b, &e, &client), stable);
            // a development build beside an install starts the install's hub too: one hub per data folder, one binary
            assert_eq!(
                unit_exe(b, &e, Path::new("/work/target/debug/drgnx")),
                stable
            );
        })
        .unwrap();
    }
}
