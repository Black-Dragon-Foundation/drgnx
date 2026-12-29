//! Tests only (`test` and the `test-support` feature): the local runner's `serve` on a thread of the test's process, on a
//! double of the OS, behind a socket pair. The hub itself has one path, the child process of [`super`].
//!
//! The thread sets saman's log scope to `<runner root>/serve.err` ([`serve_log`]) before it runs `serve`, and every
//! thread and task that `serve` starts carries it, as they carry the clock: the runner's lines go to its own file, as a
//! runner process's stderr goes to its own pipe, and never to the stderr of the process the double runs in.

use super::super::link::Session;
use super::super::queue::{LOCAL, Queue, RemoteRunner};
use super::super::transport::{Channel, Channels, Redial};
use sleipnir::serve::platform::Platform;
use sleipnir::serve::{self, Config};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex, Weak};

/// The platform `serve` runs on in a test: a double of the OS.
/// It gets the token of the thread that runs `serve`.
pub type Platforms =
    Arc<dyn Fn(&saman::Blocking, &Config) -> villa::Result<Box<dyn Platform>> + Send + Sync>;

/// A started `serve`: the hub's channels to it, and the signal that it ended.
pub(crate) struct Link {
    pub channels: Channels,
    pub ended: tokio::sync::oneshot::Receiver<i32>,
}

/// A line for the probe, and where the probe says that it wrote it.
type ProbeLine = (String, tokio::sync::oneshot::Sender<()>);

/// The running `serve`'s probe (`exec::Doubles::runner_probe`, the hub's `__test_runner_line`): a thread that `serve`'s
/// own thread starts, which writes each line it is given as a line of the runner (`annall::err_line`), as `serve`'s own
/// threads write theirs. One thread per `serve`: set at its start, and taken at its end, which ends the thread.
/// It also has the way to ask that `serve`'s loop whether it rests ([`serve::RestAsk`], the hub's `__test_runner_rest`).
#[derive(Default)]
pub struct Probe {
    lines: Mutex<Option<Sender<ProbeLine>>>,
    rest: Mutex<Option<serve::RestAsk>>,
}

impl Probe {
    /// TEXT written as a line by the running `serve`'s probe thread, and awaited: false when no `serve` runs.
    pub async fn line(&self, text: &str) -> bool {
        let (said, heard) = tokio::sync::oneshot::channel();
        let sent = saman::lock(&self.lines)
            .as_ref()
            .is_some_and(|probe| probe.send((text.to_string(), said)).is_ok());
        sent && heard.await.is_ok()
    }

    /// Returns when the loop of the running `serve` rests: nothing that a job's end set off runs or is owed. False when no
    /// `serve` runs, or when it ends first.
    pub async fn rest(&self) -> bool {
        let (said, heard) = tokio::sync::oneshot::channel();
        let asked = saman::lock(&self.rest).as_ref().is_some_and(|loop_of| {
            loop_of.ask(move || {
                annall::done(said.send(()).map_err(|_| "gone"), "the runner's rest");
            })
        });
        asked && heard.await.is_ok()
    }

    /// The probe thread of the `serve` that runs on this thread, started from this thread, so that it carries what this
    /// thread carries.
    fn start(&self) -> villa::Result<()> {
        let (lines, at_probe) = channel::<ProbeLine>();
        saman::spawn_thread("local-runner-probe", move |b| {
            while let Ok((text, said)) = saman::recv(b, &at_probe) {
                annall::err_line(&text);
                annall::done(said.send(()).map_err(|_| "gone"), "the runner's probe");
            }
        })?;
        *saman::lock(&self.lines) = Some(lines);
        Ok(())
    }

    /// The end of the probe's thread, at the end of its `serve`.
    fn end(&self) {
        drop(saman::lock(&self.lines).take());
        drop(saman::lock(&self.rest).take());
    }
}

/// The in-process runner's own log, `<root>/serve.err`: where a runner process's stderr goes (a pipe of its own, never
/// the hub's stderr). Its lines are not the hub's: a WARN of `serve` written to the hub's stderr changes a file of the
/// hub (the idle-minute test's flake). None, with a WARN, when the file cannot be opened.
fn serve_log(b: &saman::Blocking, root: &Path) -> Option<tracing::Dispatch> {
    let path = root.join("serve.err");
    match eitri::fs::append(b, &path, true) {
        Ok(file) => {
            let file = Arc::new(file);
            Some(annall::daily::subscriber_to(
                move || ServeLog(file.clone()),
                false,
            ))
        }
        Err(e) => {
            tracing::warn!(
                "runners: the local runner's log {} is not open: {e}",
                path.display()
            );
            None
        }
    }
}

/// A writer of the in-process runner's log file.
struct ServeLog(Arc<std::fs::File>);

impl std::io::Write for ServeLog {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        (&*self.0).write(buf)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        (&*self.0).flush()
    }
}

/// `serve` on CFG in a thread of its own, over a socket pair, with PROBE's thread started from that thread; the
/// channels the hub's session takes. Every thread and task that `serve` starts writes its lines to [`serve_log`].
pub(crate) fn link(cfg: &Config, platform: &Platforms, probe: &Arc<Probe>) -> villa::Result<Link> {
    let (hub, there) = UnixStream::pair().map_err(|e| villa::Error::io(e.to_string()))?;
    hub.set_nonblocking(true)
        .map_err(|e| villa::Error::io(e.to_string()))?;
    let hub = tokio::net::UnixStream::from_std(hub).map_err(|e| villa::Error::io(e.to_string()))?;
    let input = there
        .try_clone()
        .map_err(|e| villa::Error::io(e.to_string()))?;
    let (done, ended) = tokio::sync::oneshot::channel();
    let (cfg, platform, probe) = (cfg.clone(), platform.clone(), probe.clone());
    saman::spawn_thread("local-runner", move |b| {
        // the runner's lines go to its own log, which every thread and task that `serve` starts carries
        let _log = serve_log(b, &cfg.root).map(saman::log_scope);
        annall::done(probe.start(), "the runner's probe");
        let rc = serve::run_asked(
            b,
            cfg,
            input,
            there,
            |c| platform(b, c),
            |ask| *saman::lock(&probe.rest) = Some(ask),
        );
        probe.end();
        annall::done(done.send(rc).map_err(|_| "ended"), "the local runner");
    })?;
    let (r, w) = hub.into_split();
    let idle = || Channel::new(Box::new(tokio::io::sink()), Box::new(tokio::io::empty()));
    Ok(Link {
        channels: Channels {
            control: Channel::new(Box::new(w), Box::new(r)),
            bulk_in: idle(),
            bulk_out: idle(),
        },
        ended,
    })
}

/// The runner started on a thread on PLATFORM, registered as [`LOCAL`] and started again after each end of `serve`,
/// [`Redial::delay`] later.
pub(super) fn start(
    queue: &Arc<Queue>,
    cfg: Config,
    platform: Platforms,
    probe: Arc<Probe>,
    runner: RemoteRunner,
) -> villa::Result<()> {
    let first = link(&cfg, &platform, &probe)?;
    let session = Session::start(
        LOCAL,
        queue.link_of(LOCAL),
        first.channels,
        queue.route(),
        queue.link_events(),
    );
    queue.register_runner(runner, session);
    queue.keep_runner(crate::clock::spawn(
        "runners:local-runner",
        supervise(Arc::downgrade(queue), cfg, platform, probe, first.ended),
    ));
    Ok(())
}

/// Starts `serve` again after each end of it, [`Redial::delay`] later (longer after each end that came soon after the
/// last start), for as long as the queue lives.
async fn supervise(
    queue: Weak<Queue>,
    cfg: Config,
    platform: Platforms,
    probe: Arc<Probe>,
    mut ended: tokio::sync::oneshot::Receiver<i32>,
) {
    let mut lost = 0u32;
    let mut started = crate::clock::wall_secs();
    loop {
        let rc = (&mut ended).await;
        tracing::warn!("runners: the local runner's serve ended ({rc:?})");
        // a serve that ran for longer than the longest wait starts over on the shortest
        if crate::clock::wall_secs() - started > Redial::delay(u32::MAX).as_secs_f64() {
            lost = 0;
        }
        loop {
            // the backoff before dialling again: a schedule by its nature, longer after each end that came soon
            stund::Schedule::every(
                "the local runner's serve ended: dial again",
                Redial::delay(lost),
            )
            .next()
            .await;
            lost = lost.saturating_add(1);
            let Some(q) = queue.upgrade().filter(|q| !q.is_stopped()) else {
                return;
            };
            match link(&cfg, &platform, &probe) {
                Ok(next) => {
                    let session = Session::start(
                        LOCAL,
                        q.link_of(LOCAL),
                        next.channels,
                        q.route(),
                        q.link_events(),
                    );
                    annall::done(q.set_session(LOCAL, session).await, "the local runner");
                    ended = next.ended;
                    started = crate::clock::wall_secs();
                    break;
                }
                Err(e) => tracing::warn!("runners: the local runner is not started again: {e}"),
            }
        }
    }
}
