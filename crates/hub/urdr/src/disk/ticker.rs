//! The one deadline of the disks: a thread (`urdr-disks`) with its own small runtime that waits for the earliest pending
//! fall and applies it. It belongs to no store and no caller: each [`super::Disk`] holds the ticker, and the thread ends
//! when the last disk has dropped.

use super::Disk;
use super::known::Known;
use crate::{Error, Result};
use saman::lock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use stund::Instant;
use tokio::sync::Notify;

/// What the deadline thread shares with the disks.
pub(super) struct Tick {
    disks: Mutex<Vec<Known>>,
    wake: Notify,
    stop: AtomicBool,
    pub(super) ended: AtomicBool,
}

impl Tick {
    /// The earliest pending fall of the disks that live.
    fn next_due(&self) -> Option<Instant> {
        let live: Vec<Arc<Disk>> = {
            let mut disks = lock(&self.disks);
            disks.retain(Known::alive);
            disks.iter().filter_map(Known::upgrade).collect()
        };
        live.iter().filter_map(|d| d.settle_at()).min()
    }

    /// The disks whose pending fall is due at NOW settle.
    fn settle_due(&self, now: Instant) {
        // RED STUB
        if now == now {
            return;
        }
        let live: Vec<Arc<Disk>> = lock(&self.disks)
            .iter()
            .filter_map(Known::upgrade)
            .collect();
        for d in &live {
            if d.settle_at().is_some_and(|at| at <= now) {
                d.settle(now);
            }
        }
    }
}

/// Sets `ended` when the thread's body ends, however it ends.
struct Ends(Arc<Tick>);

impl Drop for Ends {
    fn drop(&mut self) {
        self.0.ended.store(true, Ordering::Release);
    }
}

pub(super) struct Ticker {
    pub(super) tick: Arc<Tick>,
}

impl Ticker {
    pub(super) fn start(clock: Option<Arc<dyn stund::Provider>>) -> Result<Arc<Ticker>> {
        let tick = Arc::new(Tick {
            disks: Mutex::new(Vec::new()),
            wake: Notify::new(),
            stop: AtomicBool::new(false),
            ended: AtomicBool::new(false),
        });
        let theirs = Arc::clone(&tick);
        // the thread ends by its own `stop`; its handle is not kept (the `ended` flag says when)
        saman::spawn_thread("urdr-disks", move |_b| {
            let _ends = Ends(Arc::clone(&theirs));
            let _clock = clock.map(stund::on_this_thread);
            saman::block_on_current(run(theirs));
        })
        .map_err(|e| Error::Io(std::io::Error::other(e.to_string())))?;
        Ok(Arc::new(Ticker { tick }))
    }

    pub(super) fn add(&self, disk: Known) {
        lock(&self.tick.disks).push(disk);
        self.wake();
    }

    pub(super) fn wake(&self) {
        self.tick.wake.notify_one();
    }
}

impl Drop for Ticker {
    fn drop(&mut self) {
        // RED STUB: no stop
        self.tick.wake.notify_one();
    }
}

/// The deadline's loop: wait for the earliest pending fall (or for news), apply what is due.
async fn run(tick: Arc<Tick>) {
    loop {
        let news = tick.wake.notified();
        tokio::pin!(news);
        // registered before the look, so news between the look and the wait wakes this wait
        news.as_mut().enable();
        if tick.stop.load(Ordering::Acquire) {
            return;
        }
        match tick.next_due() {
            None => news.await,
            Some(at) => {
                let left = at.saturating_duration_since(Instant::now());
                tokio::select! {
                    () = &mut news => {}
                    // timer: deadline: the hold is a bound the design sets; no event says it has passed
                    () = stund::sleep(left) => tick.settle_due(Instant::now()),
                }
            }
        }
    }
}
