//! The guard as a process of its own ([`super`]): the hub starts it before `agy`, holds its standard input open, and
//! it ends when that end closes. Its lines in: `starter PID` (the process that the hub started for the session) and
//! `close` (the session is open: nobody else comes in). Its lines out: `listening`, and `closed` when the door is shut,
//! which the hub waits for before the session's first message.

use std::io::BufRead as _;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::{Entry, Processes, admitted, serve};

/// The processes as `/proc` names them.
struct Proc<'a>(&'a saman::Blocking);

impl Processes for Proc<'_> {
    fn program(&self, pid: u32) -> Option<(u64, u64)> {
        id_of(self.0, Path::new(&format!("/proc/{pid}/exe")))
    }

    fn parent(&self, pid: u32) -> Option<u32> {
        let stat = eitri::fs::read_to_string(self.0, format!("/proc/{pid}/stat")).ok()?;
        // the name in brackets may hold spaces and brackets: the fields are counted after its last one
        stat.rsplit_once(')')?
            .1
            .split_whitespace()
            .nth(1)?
            .parse()
            .ok()
    }
}

/// The device and inode of the file at PATH, links followed.
fn id_of(b: &saman::Blocking, path: &Path) -> Option<(u64, u64)> {
    eitri::fs::metadata(b, path)
        .ok()
        .map(|m| (m.dev(), m.ino()))
}

/// No core dump of this process and no reader of its memory among the user's processes.
fn harden() -> villa::Result<()> {
    let one = rustix::process::Rlimit {
        current: Some(1),
        maximum: Some(1),
    };
    // 1, not 0: a piped `core_pattern` honours 1 where it ignores 0
    rustix::process::setrlimit(rustix::process::Resource::Core, one)
        .map_err(|e| villa::Error::io(e.to_string()))?;
    rustix::process::set_dumpable_behavior(rustix::process::DumpableBehavior::NotDumpable)
        .map_err(|e| villa::Error::io(e.to_string()))
}

/// The user's session bus, where the keyring is.
async fn session_bus() -> villa::Result<zbus::Connection> {
    zbus::Connection::session()
        .await
        .map_err(|e| villa::Error::io(format!("the session bus: {e}")))
}

/// Whether the entry can be served now, in the word that the hub reads: `ok`, or why not ([`super::Absent::word`]).
pub fn check() -> &'static str {
    saman::block_on_current(async {
        let Ok(bus) = session_bus().await else {
            return super::Absent::NoKeyring.word();
        };
        match Entry::new(bus).check().await {
            Ok(()) => "ok",
            Err(why) => why.word(),
        }
    })
}

/// The lines of standard input, until it closes.
fn orders() -> tokio::sync::mpsc::UnboundedReceiver<String> {
    let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
    drop(saman::spawn_thread("agy-guard:orders", move |_b| {
        for line in std::io::stdin().lock().lines() {
            let Ok(line) = line else { break };
            if tx.send(line).is_err() {
                break;
            }
        }
    }));
    rx
}

/// Serve the entry on SOCKET to the `agy` of PROGRAM, started below WRAPPERS, until standard input closes.
pub fn run(
    b: &saman::Blocking,
    socket: &Path,
    program: &Path,
    wrappers: &[PathBuf],
) -> villa::Result<()> {
    harden()?;
    let program = id_of(b, program).ok_or_else(|| villa::Error::invalid("no such program"))?;
    let wrappers: Arc<[(u64, u64)]> = wrappers.iter().filter_map(|w| id_of(b, w)).collect();
    let listener =
        eitri::socket::listen_unix(b, socket).map_err(|e| villa::Error::io(e.to_string()))?;
    listener
        .set_nonblocking(true)
        .map_err(|e| villa::Error::io(e.to_string()))?;
    saman::apart(b, "agy-guard", async {
        let entry = Arc::new(Entry::new(session_bus().await?));
        let mut door = Some(
            tokio::net::UnixListener::from_std(listener)
                .map_err(|e| villa::Error::io(e.to_string()))?,
        );
        let mut orders = orders();
        // callers that came before the hub named the process it started
        let mut waiting = Vec::new();
        let mut starter = None;
        annall::out_line("listening");
        loop {
            tokio::select! {
                order = orders.recv() => match order.as_deref() {
                    None => break,
                    Some("close") => {
                        door = None;
                        waiting.clear();
                        let path = socket.to_path_buf();
                        let removed = crate::clock::blocking(move |b| eitri::fs::remove_file(b, path)).await;
                        if let Ok(removed) = removed {
                            annall::done(removed, "keyring guard: its socket");
                        }
                        annall::out_line("closed");
                    }
                    Some(line) => {
                        if let Some(pid) = line.strip_prefix("starter ").and_then(|p| p.parse().ok()) {
                            starter = Some(pid);
                            for stream in std::mem::take(&mut waiting) {
                                admit(stream, pid, program, &wrappers, &entry).await;
                            }
                        }
                    }
                },
                caller = async { door.as_ref()?.accept().await.ok() }, if door.is_some() => {
                    let Some((stream, _)) = caller else { break };
                    match starter {
                        Some(pid) => admit(stream, pid, program, &wrappers, &entry).await,
                        None if waiting.len() < 4 => waiting.push(stream),
                        None => {}
                    }
                }
            }
        }
        Ok::<(), villa::Error>(())
    })?
}

/// Serve STREAM if its process is the `agy` that the hub started; else it is dropped.
async fn admit(
    stream: tokio::net::UnixStream,
    starter: u32,
    program: (u64, u64),
    wrappers: &Arc<[(u64, u64)]>,
    entry: &Arc<Entry>,
) {
    let pid = stream
        .peer_cred()
        .ok()
        .and_then(|c| c.pid())
        .and_then(|p| u32::try_from(p).ok());
    let Some(pid) = pid else { return };
    let wrappers = wrappers.clone();
    let may = crate::clock::blocking(move |b| admitted(&Proc(b), pid, starter, program, &wrappers))
        .await
        .unwrap_or(false);
    if !may {
        annall::err_line("keyring guard: refused a caller that is not the started agy");
        return;
    }
    let Ok(stream) = stream.into_std() else {
        return;
    };
    let built = zbus::connection::Builder::unix_stream(stream)
        .server(zbus::Guid::generate())
        .p2p()
        .build_message_stream()
        .await;
    match built {
        Ok(calls) => {
            let conn = zbus::Connection::from(&calls);
            drop(crate::clock::spawn(
                "agy-guard:caller",
                serve(conn, calls, entry.clone()),
            ));
        }
        Err(e) => tracing::warn!("keyring guard: a caller could not be served: {e}"),
    }
}
