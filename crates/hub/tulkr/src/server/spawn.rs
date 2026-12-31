//! A server's process: in the full tier of the sandbox or not at all (docs/develop/hub.md, "Language servers"). It
//! reads the worktree, its own program and the package caches, writes its own folder, has no network and none of the
//! user's variables, and sees the files that the user denies as empty.

use super::actor::{Control, ProcessEvent};
use super::memory;
use crate::host::{Host, Sandboxing};
use std::collections::VecDeque;
use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::mpsc;

/// The most folders and files of one worktree that are asked about in one question to the deny list.
// fixed: protocol — the batch of one question, not a limit on the worktree
const ASKED_AT_ONCE: usize = 512;

/// What one start needs.
#[derive(Clone, Debug)]
pub struct Start {
    /// The program, by its full path, and its arguments.
    pub command: Vec<String>,
    pub root: PathBuf,
    /// The server's own writable folder.
    pub own: PathBuf,
    pub caches: Vec<PathBuf>,
    /// What of `root` the server sees as empty.
    pub hidden: Vec<PathBuf>,
}

/// The sandbox of START for TARGET.
pub fn spec(start: &Start, target: gleipnir::Target) -> gleipnir::Spec {
    let program = start
        .command
        .first()
        .and_then(|p| Path::new(p).parent())
        .map(Path::to_path_buf);
    let mut read = vec![start.root.clone()];
    read.extend(program.clone());
    read.extend(start.caches.iter().cloned());
    let path = match &program {
        Some(dir) => format!("{}:/usr/bin:/bin", dir.display()),
        None => "/usr/bin:/bin".to_string(),
    };
    let own = start.own.display().to_string();
    gleipnir::Spec {
        read,
        write: vec![start.own.clone()],
        hide: start.hidden.clone(),
        sockets: vec![],
        binds: vec![],
        home: None,
        run: None,
        env: vec![
            ("PATH".to_owned(), path),
            ("LANG".to_owned(), "C.UTF-8".to_owned()),
            (stig::HOME_VAR.to_owned(), own.clone()),
            ("TMPDIR".to_owned(), own),
        ],
        chdir: start.root.clone(),
        net: gleipnir::Net::None,
        tmp: None,
        layers: gleipnir::Layers::for_target(target),
        extra_tcp_ports: vec![],
        trace: gleipnir::Trace::Off,
        browser: None,
        rlimits: cfg!(target_os = "linux").then(|| gleipnir::Rlimits {
            address_space: None,
            data: None,
            cpu_seconds: None,
            open_files: Some(4096),
            file_size: None,
        }),
        private: None,
    }
}

/// START in SANDBOXING: the program to run and the status pipe to hold while it runs.
pub fn invocation(
    b: &saman::Blocking,
    sandboxing: &Sandboxing,
    start: &Start,
) -> villa::Result<(draugr::Spec, Option<OwnedFd>)> {
    if sandboxing.sandbox.tier() != gleipnir::Tier::Full {
        return Err(villa::Error::unavailable(
            "the sandbox of this machine is on its reduced tier",
        ));
    }
    let target = sandboxing
        .sandbox
        .target()
        .ok_or_else(|| villa::Error::unavailable("this machine has no sandbox"))?;
    let valid = gleipnir::validate(b, spec(start, target), &sandboxing.context, target)
        .map_err(|r| villa::Error::unavailable(r.message))?;
    let prepared = sandboxing
        .sandbox
        .prepare(b, valid, start.command.clone(), None)
        .map_err(|r| villa::Error::unavailable(r.message))?;
    let mut spec = dromi::to_draugr(prepared.invocation);
    spec.stdin_null = false;
    Ok((spec, prepared.status))
}

/// Every file and folder of ROOT that the user denies; a denied folder stands for all in it. A link is not followed: the
/// sandbox gives no way out of its own roots.
pub async fn hidden<H: Host>(host: &H, root: &Path) -> villa::Result<Vec<PathBuf>> {
    let mut hidden = Vec::new();
    let mut folders = VecDeque::from([root.to_path_buf()]);
    while !folders.is_empty() {
        let next: Vec<PathBuf> = folders.drain(..folders.len().min(64)).collect();
        let entries = crate::clock::blocking(move |b| {
            let mut entries = Vec::new();
            for folder in next {
                // a folder that went away holds nothing to hide
                let Ok(found) = eitri::fs::read_dir(b, &folder) else {
                    continue;
                };
                for entry in found.flatten() {
                    let folder = entry.file_type().is_ok_and(|t| t.is_dir());
                    entries.push((entry.path(), folder));
                }
            }
            entries
        })
        .await?;
        for chunk in entries.chunks(ASKED_AT_ONCE) {
            let paths = chunk.iter().map(|(p, _)| p.clone()).collect();
            let refused = host.refusals(paths).await?;
            for ((path, folder), refused) in chunk.iter().zip(refused) {
                if refused.is_some() {
                    hidden.push(path.clone());
                } else if *folder {
                    folders.push_back(path.clone());
                }
            }
        }
    }
    Ok(hidden)
}

/// Its drop closes the channel, which ends the process as [`Control::kill`] does.
struct Kill(mpsc::UnboundedSender<()>);

impl Control for Kill {
    fn kill(&self) {
        // the process that is gone takes nothing
        if self.0.send(()).is_err() {
            tracing::debug!("a language server's process is gone already");
        }
    }
}

/// A running process: its streams, its control and what it says of itself.
pub struct Process {
    pub reader: Box<dyn AsyncRead + Send + Unpin>,
    pub writer: Box<dyn AsyncWrite + Send + Unpin>,
    pub control: Box<dyn Control>,
    pub events: mpsc::UnboundedReceiver<ProcessEvent>,
}

/// Where the scope of a server is made, and its hard limit in MiB.
pub struct Scope {
    pub runner: PathBuf,
    pub unit: String,
    pub limit: u64,
}

/// Starts SPEC, in SCOPE where the machine has scopes. STATUS stays open while the process runs.
pub async fn run(
    spec: draugr::Spec,
    scope: Option<Scope>,
    status: Option<OwnedFd>,
) -> villa::Result<Process> {
    let (spec, limit, unit) = match scope {
        Some(s) => (
            memory::scoped(spec, s.runner, &s.unit, s.limit),
            Some(s.limit),
            Some(s.unit),
        ),
        None => (spec, None, None),
    };
    let mut child = draugr::spawn_pinned(spec)
        .await
        .map_err(|e| villa::Error::unavailable(e.to_string()))?;
    let (Some(writer), Some(reader)) = (child.take_stdin(), child.take_stdout()) else {
        return Err(villa::Error::unavailable(
            "the server's process has no streams",
        ));
    };
    let (told, events) = mpsc::unbounded_channel();
    if let (Some(unit), Some(limit)) = (unit, limit) {
        watch_memory(unit, limit, told.clone());
    }
    let (kill, mut killed) = mpsc::unbounded_channel::<()>();
    crate::clock::spawn("servers:process", async move {
        let _status = status;
        let (end, by_us) = tokio::select! {
            end = child.wait() => (end, false),
            // the control asked, or was dropped
            _ = killed.recv() => (child.wait_deadline(std::time::Duration::ZERO).await, true),
        };
        let killed_for_memory =
            limit.filter(|_| !by_us && matches!(&end, Ok(Some(status)) if was_killed(status)));
        drop(told.send(ProcessEvent::Exited {
            log: child.stderr_tail(),
            killed_for_memory: killed_for_memory.map(|limit| (limit, limit)),
        }));
    });
    Ok(Process {
        reader: Box::new(reader),
        writer: Box::new(writer),
        control: Box::new(Kill(kill)),
        events,
    })
}

/// Whether the end is the kernel's kill: the signal itself, or the exit status that the sandbox gives for it.
fn was_killed(status: &std::process::ExitStatus) -> bool {
    use std::os::unix::process::ExitStatusExt;
    status.signal() == Some(9) || status.code() == Some(137)
}

/// The mark at nine tenths of the limit: an event of the kernel's, not a look at the use.
fn watch_memory(unit: String, limit: u64, told: mpsc::UnboundedSender<ProcessEvent>) {
    let told = Arc::new(told);
    crate::clock::spawn("servers:memory-watch", async move {
        kanna::memory_watch(format!("{unit}.scope"), limit << 20, 90, move || {
            told.send(ProcessEvent::HighMark {
                peak: limit * 9 / 10,
                limit,
            })
            .is_ok()
        })
        .await;
    });
}
