//! The origin's credential on a runner (docs/develop/sleipnir.md, "Sync"): a read-only token or deploy key the user
//! named for the project, held only in memory and served to one fetch.
//!
//! - A token (HTTPS) is served on a socket in `<root>/run/` (mode 0700) for the fetch's life. Git asks for it through
//!   `sleipnir credential-helper SOCKET get`, which reads it from the socket and prints it to git's pipe.
//! - A deploy key (SSH) is added on stdin to a per-fetch `ssh-agent` (with a 600 s lifetime besides), which is killed
//!   after the fetch.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use saman::owner::ThreadEnd;
use secrecy::{ExposeSecret, SecretString};

use super::{Result, refused};

/// The origin's credential. It has no `Debug`, `Clone` or `Serialize`.
pub enum OriginCred {
    /// A token git sends as the HTTPS password.
    Https(SecretString),
    /// An OpenSSH private key.
    SshKey(SecretString),
}

/// A credential being served to one fetch: the `-c` options and environment git needs. [`Served::end`] ends the
/// serving (the socket's thread stops, the agent is killed) and removes the socket. A drop without it only reports and
/// asks the socket's thread to end; an agent it leaves ends by its own 600 s lifetime.
pub(crate) struct Served {
    pub args: Vec<String>,
    pub env: Vec<(&'static str, PathBuf)>,
    end: End,
}

enum End {
    Socket {
        sock: PathBuf,
        thread: ThreadEnd,
    },
    Agent {
        sock: PathBuf,
        pid: String,
    },
    /// Ended by [`Served::end`].
    Done,
}

static NEXT: AtomicU64 = AtomicU64::new(0);

/// `p` single-quoted for the shell git runs a helper or `core.sshCommand` with.
fn quoted(p: &Path) -> Result<String> {
    match p.to_str() {
        Some(s) if !s.contains(['\'', '\n']) => Ok(format!("'{s}'")),
        _ => Err(refused(
            p.as_os_str().as_bytes(),
            "a path git's shell can't quote",
        )),
    }
}

/// Starts serving `cred` under the runner folder `root`; `helper` is the `sleipnir` binary git runs.
pub(crate) fn serve(
    b2: &saman::Blocking,
    root: &Path,
    cred: &OriginCred,
    helper: &Path,
) -> Result<Served> {
    let dir = root.join("run");
    eitri::fs::create_dir_all(b2, &dir)?;
    eitri::fs::set_permissions(b2, &dir, fs::Permissions::from_mode(0o700))?;
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();
    match cred {
        OriginCred::Https(token) => {
            if token.expose_secret().contains(['\n', '\0']) {
                return Err(refused(b"the origin token", "a newline or NUL in it"));
            }
            let sock = dir.join(format!("cred-{pid}-{n}.sock"));
            let arg = format!(
                "credential.helper=!{} credential-helper {}",
                quoted(helper)?,
                quoted(&sock)?
            );
            remove_if_there(b2, &sock)?;
            let l = eitri::socket::listen_unix(b2, &sock)?;
            eitri::fs::set_permissions(b2, &sock, fs::Permissions::from_mode(0o600))?;
            let stop = Arc::new(AtomicBool::new(false));
            let token = SecretString::from(token.expose_secret().to_owned());
            let st = stop.clone();
            let at = sock.clone();
            let thread = ThreadEnd::start(
                "sleipnir-cred",
                move || {
                    stop.store(true, Ordering::SeqCst);
                    // wakes the accept, which then sees the stop (a failed connect: the thread already ended)
                    // the ask runs where the end runs: a thread with a token, which this makes for itself
                    drop(saman::entry(|b| eitri::socket::connect_unix(b, &at)));
                },
                move |_b| {
                    for s in l.incoming() {
                        if st.load(Ordering::SeqCst) {
                            break;
                        }
                        if let Ok(mut s) = s {
                            // a fetch that went away before it read the token has nothing to be told
                            drop(s.write_all(token.expose_secret().as_bytes()));
                        }
                    }
                },
            )
            .map_err(io::Error::other)?;
            Ok(Served {
                args: vec!["-c".into(), arg],
                env: vec![],
                end: End::Socket { sock, thread },
            })
        }
        OriginCred::SshKey(key) => {
            let sock = dir.join(format!("agent-{pid}-{n}.sock"));
            let ssh = format!(
                "core.sshCommand=ssh -o IdentityAgent={} -o BatchMode=yes",
                quoted(&sock)?
            );
            remove_if_there(b2, &sock)?;
            // ssh-agent forks once its socket listens, and its parent prints the agent's pid and exits: that exit
            // is the handshake
            let sock_arg = sock.to_string_lossy().into_owned();
            let out = crate::tool::limited(
                b2,
                Path::new("ssh-agent"),
                &["-s", "-t", "600", "-a", sock_arg.as_str()],
                &[],
                AGENT_LIMIT,
            )
            .map_err(io::Error::other)?;
            let text = String::from_utf8_lossy(&out.stdout);
            let agent = text
                .split("SSH_AGENT_PID=")
                .nth(1)
                .and_then(|r| r.split(';').next())
                .filter(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()));
            let Some(agent) = agent.filter(|_| out.status.success()) else {
                return Err(io::Error::other(format!(
                    "ssh-agent: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ))
                .into());
            };
            // from here a failure kills the agent: the drop
            let served = Served {
                args: vec!["-c".into(), ssh],
                env: vec![("SSH_AUTH_SOCK", sock.clone())],
                end: End::Agent {
                    sock: sock.clone(),
                    pid: agent.to_string(),
                },
            };
            let mut input = key.expose_secret().as_bytes().to_vec();
            if input.last() != Some(&b'\n') {
                input.push(b'\n');
            }
            let mut add = crate::tool::spec(
                b2,
                Path::new("ssh-add"),
                &["-q", "-"],
                &[
                    ("SSH_AUTH_SOCK", sock_arg.as_str()),
                    ("SSH_ASKPASS_REQUIRE", "never"),
                ],
            );
            add.stdin_null = false;
            let out = draugr::run_with_input(b2, add, input, AGENT_LIMIT)?;
            if !out.status.success() {
                return Err(
                    io::Error::other(format!("ssh-add: {}", out.stderr_text().trim())).into(),
                );
            }
            Ok(served)
        }
    }
}

impl Served {
    /// The serving ends where the fetch ran (B is that thread's token): the socket's thread stops and is joined, or the
    /// agent is killed; the socket is removed.
    pub(crate) fn end(mut self, b: &saman::Blocking) {
        match std::mem::replace(&mut self.end, End::Done) {
            End::Socket { sock, mut thread } => {
                // a panicked serving thread has nothing more to give
                thread.end(AGENT_LIMIT);
                forget(b, &sock);
            }
            End::Agent { sock, pid } => {
                let at = sock.to_string_lossy().into_owned();
                let killed = crate::tool::limited(
                    b,
                    Path::new("ssh-agent"),
                    &["-k"],
                    &[
                        ("SSH_AGENT_PID", pid.as_str()),
                        ("SSH_AUTH_SOCK", at.as_str()),
                    ],
                    AGENT_LIMIT,
                );
                if let Err(e) = killed {
                    tracing::warn!("sleipnir: the fetch's ssh-agent was not stopped: {e}");
                }
                forget(b, &sock);
            }
            End::Done => {}
        }
    }
}

impl Drop for Served {
    /// A drop without [`Served::end`] reports; the socket's thread is asked to end (its own drop), the socket is removed
    /// only when the thread unwinds from a panic, and an agent is left (it ends by its 600 s lifetime): a drop never
    /// waits and never runs a tool.
    fn drop(&mut self) {
        match &self.end {
            End::Socket { sock, .. } | End::Agent { sock, .. } => {
                tracing::error!("sleipnir: a served credential was dropped without its end");
                saman::unwinding(|b| forget(b, sock));
            }
            End::Done => {}
        }
    }
}

/// How long `ssh-agent` may take to start or stop.
const AGENT_LIMIT: std::time::Duration = std::time::Duration::from_secs(30);

/// Removes the socket of a fetch that is over; one already gone is as good.
fn forget(b: &saman::Blocking, sock: &Path) {
    if let Err(e) = remove_if_there(b, sock) {
        tracing::warn!("sleipnir: {}: {e}", sock.display());
    }
}

fn remove_if_there(b: &saman::Blocking, p: &Path) -> io::Result<()> {
    match eitri::fs::remove_file(b, p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// `sleipnir credential-helper SOCKET OP`: for `get`, the token from SOCKET as git's password; any other operation
/// (`store`, `erase`) does nothing. Git's request on stdin is read whole first.
pub fn helper(b: &saman::Blocking, sock: &Path, op: &str) -> io::Result<()> {
    io::copy(&mut io::stdin().lock(), &mut io::sink())?;
    if op != "get" {
        return Ok(());
    }
    let mut token = Vec::new();
    eitri::socket::connect_unix(b, sock)?.read_to_end(&mut token)?;
    let mut msg = b"username=x-access-token\npassword=".to_vec();
    msg.extend_from_slice(&token);
    msg.push(b'\n');
    token.fill(0);
    std::hint::black_box(&token);
    // git's credential protocol: the lines, then the newline `cli_out` adds
    msg.pop();
    match String::from_utf8(msg) {
        Ok(text) => {
            let r = annall::cli_out(&text).map_err(io::Error::other);
            let mut bytes = text.into_bytes();
            bytes.fill(0);
            std::hint::black_box(&bytes);
            r
        }
        Err(e) => {
            let mut bytes = e.into_bytes();
            bytes.fill(0);
            Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the token is not text",
            ))
        }
    }
}
