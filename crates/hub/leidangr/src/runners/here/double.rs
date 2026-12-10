//! Tests only (`test` and the `test-support` feature): the local runner's `serve` on a thread of the test's process, on a
//! double of the OS, behind a socket pair. The hub itself has one path, the child process of [`super`].

use super::super::link::Session;
use super::super::queue::{LOCAL, Queue, RemoteRunner};
use super::super::transport::{Channel, Channels, Redial};
use sleipnir::serve::platform::Platform;
use sleipnir::serve::{self, Config};
use std::os::unix::net::UnixStream;
use std::sync::{Arc, Weak};

/// The platform `serve` runs on in a test: a double of the OS.
/// It gets the token of the thread that runs `serve`.
pub type Platforms =
    Arc<dyn Fn(&saman::Blocking, &Config) -> villa::Result<Box<dyn Platform>> + Send + Sync>;

/// A started `serve`: the hub's channels to it, and the signal that it ended.
pub(crate) struct Link {
    pub channels: Channels,
    pub ended: tokio::sync::oneshot::Receiver<i32>,
}

/// `serve` on CFG in a thread of its own, over a socket pair; the channels the hub's session takes.
pub(crate) fn link(cfg: &Config, platform: &Platforms) -> villa::Result<Link> {
    let (hub, there) = UnixStream::pair().map_err(|e| villa::Error::io(e.to_string()))?;
    hub.set_nonblocking(true)
        .map_err(|e| villa::Error::io(e.to_string()))?;
    let hub = tokio::net::UnixStream::from_std(hub).map_err(|e| villa::Error::io(e.to_string()))?;
    let input = there
        .try_clone()
        .map_err(|e| villa::Error::io(e.to_string()))?;
    let (done, ended) = tokio::sync::oneshot::channel();
    let (cfg, platform) = (cfg.clone(), platform.clone());
    saman::spawn_thread("local-runner", move |b| {
        let rc = serve::run_on(b, cfg, input, there, |c| platform(b, c));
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
    runner: RemoteRunner,
) -> villa::Result<()> {
    let first = link(&cfg, &platform)?;
    let session = Session::start(LOCAL, first.channels, queue.route(), queue.link_events());
    queue.register_runner(runner, session);
    queue.keep_runner(crate::clock::spawn(
        "runners:local-runner",
        supervise(Arc::downgrade(queue), cfg, platform, first.ended),
    ));
    Ok(())
}

/// Starts `serve` again after each end of it, [`Redial::delay`] later (longer after each end that came soon after the
/// last start), for as long as the queue lives.
async fn supervise(
    queue: Weak<Queue>,
    cfg: Config,
    platform: Platforms,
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
            match link(&cfg, &platform) {
                Ok(next) => {
                    let session = Session::start(LOCAL, next.channels, q.route(), q.link_events());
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
