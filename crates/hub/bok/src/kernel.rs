//! One running kernel (design §5.2): its process, its connection, its sockets, and how it ends.
//!
//! The process starts with draugr in a group of its own, with an allowlisted environment (the key is in the connection file, never
//! in the environment or the argv) and `JUPYTER_RUNTIME_DIR` pointing into the session's private folder. **`child.wait` is the death
//! signal**; the heartbeat is not used (a busy kernel's heartbeat thread still answers, and a dead one is seen by its exit). Ready
//! means the kernel answered `kernel_info_request` and published its first `status` on iopub; every wait has a deadline and a
//! kernel that misses it is killed, group and all. A kernel whose queue passes the flood limit is killed too.

use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;
use tokio::sync::watch;

use super::session::{Channel, Event, Limits, Session};
use super::spec::{Connection, Interrupt, Kernelspec, Transport, private_folder};
use super::wire::Message;
use stofn::ports::Block;

/// The hub's variables a kernel inherits (a kernel is an ordinary session program, like the terminal's shell).
const ENV_ALLOW: &[&str] = &[
    "PATH",
    stig::HOME_VAR,
    "USER",
    "LOGNAME",
    "SHELL",
    "LANG",
    "LANGUAGE",
    "TERM",
    "TMPDIR",
    stig::SYSTEM_RUNTIME_VAR,
    stig::Xdg::Data.var(),
    stig::Xdg::Config.var(),
    stig::Xdg::Cache.var(),
    stig::SYSTEM_DATA_DIRS_VAR,
    stig::SYSTEM_CONFIG_DIRS_VAR,
    "VIRTUAL_ENV",
    "CONDA_PREFIX",
    "CONDA_DEFAULT_ENV",
    "JUPYTER_PATH",
    "JUPYTER_CONFIG_DIR",
    "JUPYTER_DATA_DIR",
];

#[derive(Clone, Copy, Debug)]
pub struct Timeouts {
    /// From the spawn to Ready.
    pub ready: Duration,
    /// How often `kernel_info_request` is sent until the kernel answers.
    pub ping: Duration,
    /// An orderly shutdown's wait, before the group is killed.
    pub grace: Duration,
    pub limits: Limits,
}

impl Default for Timeouts {
    fn default() -> Timeouts {
        Timeouts {
            ready: Duration::from_secs(60),
            ping: Duration::from_secs(1),
            grace: Duration::from_secs(3),
            limits: Limits::default(),
        }
    }
}

/// How the process ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exit {
    pub code: Option<i32>,
    pub signal: Option<i32>,
    pub stderr: String,
}

impl std::fmt::Display for Exit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (self.code, self.signal) {
            (Some(c), _) => write!(f, "exited with {c}")?,
            (_, Some(s)) => write!(f, "was killed by signal {s}")?,
            _ => write!(f, "ended")?,
        }
        let tail = self.stderr.trim();
        if tail.is_empty() {
            Ok(())
        } else {
            write!(f, ": {tail}")
        }
    }
}

#[derive(Debug)]
pub enum KernelEvent {
    Message(Channel, Box<Message>),
    /// A socket failed.
    Closed(Channel, String),
    /// The kernel flooded the hub and was killed.
    Flood,
    /// The process is gone (reported again on every later call).
    Exited(Exit),
}

/// A kernel is refused in a sealed session (design §5.6): it runs the user's code unconfined, as a program run from a terminal does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal(pub &'static str);

/// Refuse to start a kernel for a session whose launch is enforced by a sandbox.
pub fn refuse_when_sealed(plan: &las::LaunchPlan) -> Result<(), Refusal> {
    match plan.enforced {
        las::Enforced::Yes => Err(Refusal(
            "a notebook kernel runs unconfined and is not started in a sealed session",
        )),
        las::Enforced::No(_) => Ok(()),
    }
}

pub struct Kernel {
    pub name: String,
    session: Session,
    /// Its end deletes the connection file (`shutdown` and `kill` end it; a drop leaves the file to the sweep).
    conn: Option<Connection>,
    /// The loopback ports a tcp kernel was given: held while it lives, given back with it.
    _block: Option<Block>,
    pid: i32,
    exit: watch::Receiver<Option<Exit>>,
    interrupt: Interrupt,
    session_id: String,
    grace: Duration,
}

fn random_hex(n: usize) -> villa::Result<String> {
    let mut b = vec![0u8; n];
    getrandom::fill(&mut b).map_err(|e| villa::Error::invalid(format!("no random bytes: {e}")))?;
    Ok(b.iter().map(|x| format!("{x:02x}")).collect())
}

/// Whether PATH is a socket we own (the kernel binds its sockets itself; the hub never connects to anything else).
fn is_our_socket(b: &saman::Blocking, path: &Path) -> bool {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    // SAFETY: geteuid has no preconditions.
    let me = unsafe { libc::geteuid() };
    eitri::fs::symlink_metadata(b, path).is_ok_and(|m| m.file_type().is_socket() && m.uid() == me)
}

/// How long to wait for a killed kernel's process to be reaped.
pub const END_WITHIN: Duration = Duration::from_secs(5);

/// A kernel started and not yet handed over: dropped, it takes the kernel's group down.
struct Spawned(Option<i32>);

impl Drop for Spawned {
    fn drop(&mut self) {
        if let Some(pid) = self.0 {
            kill_group_now(pid);
        }
    }
}

fn kill_group_now(pid: i32) {
    if pid > 1 {
        // SAFETY: kill(2) has no memory effects; a negative pid is the group, and 1 and below are never sent.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
}

/// How one start talks to its kernel.
enum Wire {
    Ipc,
    /// Over loopback ports: the block a test claimed, else one claimed here.
    Tcp(Option<Block>),
}

/// Why a start failed; REFUSED: the kernel's process ended before it made any socket (it could not bind what the connection
/// file asked for), so a start over another transport is worth one try.
struct Fail {
    why: villa::Error,
    refused: bool,
}

impl From<villa::Error> for Fail {
    fn from(why: villa::Error) -> Fail {
        Fail {
            why,
            refused: false,
        }
    }
}

impl Kernel {
    /// Start SPEC's kernel with the connection id ID (a file `kernel-ID.json` in FOLDER, the session's private folder) in CWD, and
    /// return when it is ready, or why it is not (the process and the file are gone then). Over ipc unless the kernelspec says tcp;
    /// an ipc start whose kernel ended before it made a socket is made once more over tcp (the error then names both).
    pub async fn start(
        spec: &Kernelspec,
        folder: &Path,
        id: &str,
        cwd: &Path,
        t: Timeouts,
    ) -> villa::Result<Kernel> {
        Self::start_on(spec, folder, id, cwd, t, None).await
    }

    /// [`Kernel::start`], over tcp on CLAIMED (ports a test claimed itself) when given.
    pub(crate) async fn start_on(
        spec: &Kernelspec,
        folder: &Path,
        id: &str,
        cwd: &Path,
        t: Timeouts,
        claimed: Option<Block>,
    ) -> villa::Result<Kernel> {
        if claimed.is_some() || spec.transport == Transport::Tcp {
            return Self::attempt(spec, folder, id, cwd, t, Wire::Tcp(claimed))
                .await
                .map_err(|f| f.why);
        }
        match Self::attempt(spec, folder, id, cwd, t, Wire::Ipc).await {
            Ok(k) => Ok(k),
            Err(ipc) if ipc.refused => {
                tracing::info!(target: "drgnx::notebook", "kernel {} refused ipc ({}); trying tcp", spec.name, ipc.why.message());
                match Self::attempt(spec, folder, id, cwd, t, Wire::Tcp(None)).await {
                    Ok(k) => Ok(k),
                    Err(tcp) => Err(villa::Error::invalid(format!(
                        "over ipc: {}; over tcp: {}",
                        ipc.why.message(),
                        tcp.why.message()
                    ))),
                }
            }
            Err(ipc) => Err(ipc.why),
        }
    }

    async fn attempt(
        spec: &Kernelspec,
        folder: &Path,
        id: &str,
        cwd: &Path,
        t: Timeouts,
        wire: Wire,
    ) -> Result<Kernel, Fail> {
        use std::os::unix::process::ExitStatusExt;
        // the folder is checked here, not trusted from the caller: a kernel's sockets and key live in it
        let checked = folder.to_path_buf();
        let folder = saman::blocking::FS
            .run("bok-private-folder", move |b| private_folder(b, &checked))
            .await??;
        let folder = folder.as_path();
        let session_id = random_hex(8)?;
        let identity = format!("drgnx-{}", random_hex(8)?);
        // the connection file is written on the FS class: this is async code
        let at = (folder.to_path_buf(), id.to_string(), spec.name.clone());
        let (conn, block) = match wire {
            Wire::Ipc => {
                let conn = saman::blocking::FS
                    .run("bok-connection", move |b| {
                        Connection::create(b, &at.0, &at.1, &at.2)
                    })
                    .await??;
                (conn, None)
            }
            Wire::Tcp(claimed) => {
                // ports nobody else on this machine holds (`debug::ports`' machine-wide locks); each is checked to be the
                // kernel's own before the hub connects to it
                let block = match claimed {
                    Some(b) => b,
                    None => {
                        saman::blocking::FS
                            .run("claim", move |b2| stofn::ports::machine().claim(b2))
                            .await??
                    }
                };
                let p = block.ports();
                let ports = [p[0], p[1], p[2], p[3], p[4]];
                let conn = saman::blocking::FS
                    .run("bok-connection", move |b| {
                        Connection::create_tcp(b, &at.0, &at.1, &at.2, ports)
                    })
                    .await??;
                (conn, Some(block))
            }
        };
        let argv = spec.argv_for(&conn.path);
        let Some(program) = argv.first() else {
            conn.end_async().await;
            return Err(villa::Error::invalid("the kernelspec has no command").into());
        };
        let runtime_dir: &OsStr = folder.as_os_str();
        let mut set: Vec<(&str, &OsStr)> = vec![("JUPYTER_RUNTIME_DIR", runtime_dir)];
        for (k, v) in &spec.env {
            set.push((k.as_str(), OsStr::new(v.as_str())));
        }
        let spawned = draugr::spawn(draugr::Spec {
            program: PathBuf::from(program),
            args: argv[1..].iter().map(Into::into).collect(),
            env: draugr::env::build(ENV_ALLOW, &["LC_"], &set),
            cwd: Some(cwd.to_path_buf()),
            stdin_null: true,
            pass_fds: Vec::new(),
            new_session: false,
        })
        .await;
        let mut child = match spawned {
            Ok(c) => c,
            Err(e) => {
                conn.end_async().await;
                return Err(
                    villa::Error::unavailable(format!("cannot start {program}: {e}")).into(),
                );
            }
        };
        let pid = child.id();
        // from here the kernel is ours to end: a start dropped part way (the caller gave up) takes it down
        let mut guard = Spawned(Some(pid));
        // a kernel's stdout is noise, but an unread pipe would stop it
        if let Some(mut out) = child.take_stdout() {
            crate::clock::spawn("notebook-kernel-stdout", async move {
                annall::done(
                    tokio::io::copy(&mut out, &mut tokio::io::sink()).await,
                    "tokio::io::copy",
                );
            });
        }
        let (exit_tx, exit) = watch::channel::<Option<Exit>>(None);
        crate::clock::spawn("notebook-kernel-wait", async move {
            let status = child.wait().await.ok().flatten();
            // the leader is gone: what it forked goes now, before anything can ask for it (the group id is still ours while a
            // member lives, and nothing signals it after the exit is known)
            kill_group_now(pid);
            annall::done(
                exit_tx.send(Some(Exit {
                    code: status.and_then(|s| s.code()),
                    signal: status.and_then(|s| s.signal()),
                    stderr: child.stderr_tail(),
                })),
                "exit_tx send",
            );
        });
        let bring_up = async {
            wait_endpoints(&conn, pid, &mut exit.clone(), t.ready).await?;
            let mut session = Session::connect(&conn, &identity, t.limits).await?;
            // asked again once connected: the listeners are still the kernel's alone (a listener that took the port
            // between the first check and the connect is named, and nothing more is sent)
            if let Some(ports) = conn.ports
                && !tcp_listeners_are_the_kernels(ports, pid).await?
            {
                return Err(villa::Error::unavailable(
                    "the kernel's ports have no listener after the connect",
                )
                .into());
            }
            ready(&mut session, &session_id, &mut exit.clone(), t.ping).await?;
            Ok::<Session, Fail>(session)
        };
        match crate::clock::timeout(t.ready, bring_up).await {
            Ok(Ok(session)) => {
                guard.0 = None;
                Ok(Kernel {
                    name: spec.name.clone(),
                    session,
                    conn: Some(conn),
                    _block: block,
                    pid,
                    exit,
                    interrupt: spec.interrupt,
                    session_id,
                    grace: t.grace,
                })
            }
            Ok(Err(e)) => {
                kill_group_now(pid);
                conn.end_async().await;
                Err(e)
            }
            Err(_) => {
                kill_group_now(pid);
                conn.end_async().await;
                Err(villa::Error::timeout(format!(
                    "the kernel {} was not ready within {} s",
                    spec.name,
                    t.ready.as_secs_f64()
                ))
                .into())
            }
        }
    }

    pub fn pid(&self) -> i32 {
        self.pid
    }

    /// The next thing that happened: messages first, then the process's end.
    pub async fn next(&mut self) -> KernelEvent {
        let mut exit = self.exit.clone();
        tokio::select! {
            biased;
            e = self.session.next() => match e {
                Some(Event::Message { channel, message, .. }) => KernelEvent::Message(channel, message),
                Some(Event::Closed { channel, why }) => KernelEvent::Closed(channel, why),
                Some(Event::Flood) => {
                    if self.exit.borrow().is_none() {
                        kill_group_now(self.pid);
                    }
                    KernelEvent::Flood
                }
                None => KernelEvent::Exited(self.wait_exit().await),
            },
            e = exited(&mut exit) => KernelEvent::Exited(e),
        }
    }

    async fn wait_exit(&self) -> Exit {
        self.bounded_exit().await
    }

    /// Send a request on CHANNEL; its `msg_id`.
    pub fn request(
        &self,
        channel: Channel,
        msg_type: &str,
        content: serde_json::Value,
    ) -> villa::Result<String> {
        let m = Message::request(&self.session_id, msg_type, content);
        self.session.send(channel, &m)?;
        Ok(m.header.msg_id)
    }

    /// Send MESSAGE (a reply built by the caller, e.g. `input_reply`) on CHANNEL.
    pub fn send(&self, channel: Channel, message: &Message) -> villa::Result<()> {
        self.session.send(channel, message)
    }

    /// Interrupt what is running: SIGINT to the kernel's group, or an `interrupt_request` on control for a kernelspec that asks
    /// for it.
    pub fn interrupt(&self) -> villa::Result<()> {
        match self.interrupt {
            Interrupt::Message => self
                .request(Channel::Control, "interrupt_request", json!({}))
                .map(|_| ()),
            Interrupt::Signal => {
                if self.pid <= 1 {
                    return Err(villa::Error::invalid("no kernel process"));
                }
                // once the leader is reaped its group id is not ours to signal
                if self.exit.borrow().is_some() {
                    return Err(villa::Error::invalid("the kernel has ended"));
                }
                // SAFETY: kill(2) has no memory effects; the group of a kernel this hub started.
                if unsafe { libc::kill(-self.pid, libc::SIGINT) } == 0 {
                    Ok(())
                } else {
                    Err(villa::Error::invalid(format!(
                        "cannot interrupt the kernel: {}",
                        std::io::Error::last_os_error()
                    )))
                }
            }
        }
    }

    /// End the kernel: ask it to shut down, give it the grace, then kill its group. The connection file goes with `self`.
    pub async fn shutdown(mut self) -> Exit {
        let exit = self.shutdown_process().await;
        self.end_connection().await;
        exit
    }

    /// The connection file and the ipc socket files removed.
    async fn end_connection(&mut self) {
        if let Some(c) = self.conn.take() {
            c.end_async().await;
        }
    }

    async fn shutdown_process(&self) -> Exit {
        let mut exit = self.exit.clone();
        if let Some(e) = exit.borrow().clone() {
            return e;
        }
        annall::done(
            self.request(
                Channel::Control,
                "shutdown_request",
                json!({"restart": false}),
            ),
            "kernel",
        );
        if let Ok(e) = crate::clock::timeout(self.grace, exited(&mut exit)).await {
            // it went by itself, and the group went with it (see the wait task)
            return e;
        }
        // the leader is still there: the group is ours to take down

        draugr::kill_group(self.pid, Duration::ZERO, &draugr::RealSignaller).await;
        self.bounded_exit().await
    }

    /// The exit, waited for no longer than [`END_WITHIN`].
    async fn bounded_exit(&self) -> Exit {
        let mut exit = self.exit.clone();
        match exited_within(&mut exit, END_WITHIN).await {
            Ok(e) => e,
            // we stopped waiting: the report says so, and says nothing of the process
            Err(stund::Elapsed) => Exit {
                code: None,
                signal: None,
                stderr: "gave up waiting for the kernel to end".into(),
            },
        }
    }

    /// Kill the group now and wait for the process.
    pub async fn kill(mut self) -> Exit {
        if self.exit.borrow().is_none() {
            kill_group_now(self.pid);
        }
        let exit = self.bounded_exit().await;
        self.end_connection().await;
        exit
    }
}

impl Drop for Kernel {
    fn drop(&mut self) {
        if self.exit.borrow().is_none() {
            kill_group_now(self.pid);
        }
    }
}

/// How many bounded waits were made (a test pins that `kill` and `bounded_exit` make theirs through `exited_within`).
#[cfg(test)]
pub(crate) static BOUNDED_WAITS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

/// The exit if it happens within D (on the hub's clock), else [`stund::Elapsed`]: we stopped waiting, the process may
/// still be there.
pub(crate) async fn exited_within(
    rx: &mut watch::Receiver<Option<Exit>>,
    d: Duration,
) -> Result<Exit, stund::Elapsed> {
    #[cfg(test)]
    BOUNDED_WAITS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    crate::clock::timeout(d, exited(rx)).await
}

/// The exit, whenever it has happened.
async fn exited(rx: &mut watch::Receiver<Option<Exit>>) -> Exit {
    loop {
        if let Some(e) = rx.borrow_and_update().clone() {
            return e;
        }
        if rx.changed().await.is_err() {
            return rx.borrow().clone().unwrap_or(Exit {
                code: None,
                signal: None,
                stderr: String::new(),
            });
        }
    }
}

/// Wait until the kernel's four sockets are there, or the process has ended (a refusal: it made none). Over ipc they are files that
/// are sockets of ours. Over tcp they are loopback ports whose every listener is in the kernel's process group
/// (`debug::ports::owned`): the hub never connects to a port on a probe, because the port the hub claimed and the bind the
/// kernel makes are apart, and a listener that is not the kernel's is an error naming the port, never connected to.
/// Whether the four channels' ports each have listeners that are the kernel's own (its process or group PID) and that no other
/// process of this account can join (`Ok(true)` for all), not all there yet (`Ok(false)`), or one that is not (an error
/// naming the port: nothing is connected to it).
async fn tcp_listeners_are_the_kernels(ports: [u16; 5], pid: i32) -> villa::Result<bool> {
    let four = [ports[0], ports[1], ports[2], ports[3]];
    crate::clock::blocking(move |b| {
        let mut all = true;
        for p in four {
            match stofn::ports::exclusively_owned(b, p, &[pid]) {
                Ok(true) => {}
                Ok(false) => all = false,
                Err(e) => return Err(e),
            }
        }
        Ok(all)
    })
    .await
    .map_err(|e| villa::Error::invalid(format!("the port check failed: {e}")))?
}

/// The kernel's endpoints are its own, or it ended, or WITHIN passed. Nothing announces a listener that is not there
/// yet, so this is a lease on the kernel's sockets (ending in a typed refusal), not an event wait.
async fn wait_endpoints(
    conn: &Connection,
    pid: i32,
    exit: &mut watch::Receiver<Option<Exit>>,
    within: Duration,
) -> Result<(), Fail> {
    let mut lease = stund::Lease::new("the kernel's listeners", Duration::from_millis(25), within);
    loop {
        let all = match conn.ports {
            None => {
                let paths: Vec<Option<PathBuf>> = ["shell", "iopub", "stdin", "control"]
                    .iter()
                    .map(|c| conn.socket(c))
                    .collect();
                saman::blocking::FS
                    .run("bok-endpoints", move |b| {
                        paths
                            .iter()
                            .all(|p| p.as_deref().is_some_and(|p| is_our_socket(b, p)))
                    })
                    .await
                    .map_err(Fail::from)?
            }
            Some(ports) => tcp_listeners_are_the_kernels(ports, pid).await?,
        };
        if all {
            return Ok(());
        }
        if let Some(e) = exit.borrow().clone() {
            return Err(Fail {
                why: villa::Error::unavailable(format!("the kernel {e} before it was ready")),
                refused: true,
            });
        }
        if let Err(expired) = lease.tick().await {
            return Err(Fail {
                why: villa::Error::unavailable(format!("the kernel never became ready: {expired}")),
                refused: true,
            });
        }
    }
}

/// Ready: `kernel_info_reply` on shell and the first `status` on iopub (the SUB's subscription has taken hold then), asking again
/// every PING until both have come: a status published before the subscription took hold is lost, and a kernel
/// publishes a new one for every request.
async fn ready(
    session: &mut Session,
    session_id: &str,
    exit: &mut watch::Receiver<Option<Exit>>,
    ping: Duration,
) -> villa::Result<()> {
    let (mut info, mut status) = (false, false);
    // the first request goes at once; after that a request is asked again only when PING passes with no traffic from the
    // kernel: one deadline that any message from the kernel moves on, never a fixed tick
    session.send(
        Channel::Shell,
        &Message::request(session_id, "kernel_info_request", json!({})),
    )?;
    // timer: peer-may-vanish — a status published before the SUB's subscription took hold is lost, and nothing tells the
    // subscriber that the subscription arrived: the kernel's silence is the only sign
    let mut quiet = std::pin::pin!(crate::clock::sleep(ping));
    while !(info && status) {
        tokio::select! {
            biased;
            e = session.next() => {
                match e {
                    Some(Event::Message { channel: Channel::Shell, message, .. }) if message.header.msg_type == "kernel_info_reply" => info = true,
                    Some(Event::Message { channel: Channel::Iopub, message, .. }) if message.header.msg_type == "status" => status = true,
                    Some(Event::Message { .. }) => {}
                    Some(Event::Closed { channel, why }) => return Err(villa::Error::invalid(format!("the kernel's {} socket failed: {why}", channel.name()))),
                    Some(Event::Flood) => return Err(villa::Error::invalid("the kernel flooded the hub while starting")),
                    None => return Err(villa::Error::invalid("the kernel's sockets ended")),
                }
                // traffic from the kernel: the silence starts again
                // timer: peer-may-vanish — the same deadline, moved on by what the kernel said
                quiet.set(crate::clock::sleep(ping));
            },
            e = exited(exit) => return Err(villa::Error::invalid(format!("the kernel {e} before it was ready"))),
            () = &mut quiet => {
                session.send(Channel::Shell, &Message::request(session_id, "kernel_info_request", json!({})))?;
                // timer: peer-may-vanish — the same deadline, after the new request
                quiet.set(crate::clock::sleep(ping));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_live;
