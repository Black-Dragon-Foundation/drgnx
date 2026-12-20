//! The disks of one owner: a device id to its [`Disk`], and the one deadline thread that the first disk starts.

use super::known::Known;
use super::ticker::Ticker;
use super::{Disk, Member};
use crate::{Error, Result};
use saman::lock;
use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

/// The disks of one owner (the hub, or a store opened alone): a device id to its [`Disk`].
#[derive(Clone)]
pub struct Disks(pub(super) Arc<DisksInner>);

pub(super) struct DisksInner {
    /// The clock of the deadline thread (none: the system's, or the one of the thread that made the `Disks`).
    clock: Option<Arc<dyn stund::Provider>>,
    hold: Duration,
    disks: Mutex<HashMap<u64, Known>>,
    /// The deadline thread, to start it with the first disk and to find it for the next ones.
    pub(super) ticker: Mutex<Weak<Ticker>>,
    /// The fault drill's hold of the sync threads of these disks' stores (test-hooks).
    #[cfg(feature = "test-hooks")]
    sync_hold: Arc<super::hold::SyncHold>,
}

impl Default for Disks {
    /// The system's clock (or the clock of this thread) and the default hold.
    fn default() -> Disks {
        Disks::new(
            stund::current_provider(),
            crate::pressure::Limits::DEFAULT.hold,
        )
    }
}

impl Disks {
    /// Disks whose deadline runs on CLOCK and whose states hold HOLD before they fall.
    pub fn new(clock: Option<Arc<dyn stund::Provider>>, hold: Duration) -> Disks {
        Disks(Arc::new(DisksInner {
            clock,
            hold,
            disks: Mutex::new(HashMap::new()),
            ticker: Mutex::new(Weak::new()),
            #[cfg(feature = "test-hooks")]
            sync_hold: Arc::default(),
        }))
    }

    /// The fault drill (test-hooks): the sync threads of every store on these disks wait before their next checkpoint
    /// while ON; with ASK each open one is asked for a checkpoint now (so, with ON, each waits in the hold). Returns how
    /// many were asked.
    #[cfg(feature = "test-hooks")]
    pub fn hold_sync(&self, on: bool, ask: bool) -> usize {
        self.0.sync_hold.set(on, ask)
    }

    /// The fault drill (test-hooks): how many sync threads of these disks' stores wait in the hold now.
    #[cfg(feature = "test-hooks")]
    pub fn held_syncs(&self) -> usize {
        self.0.sync_hold.waiting()
    }

    /// BEFORE (a test's own hold of one sync thread, if any), then the drill's hold of these disks (test-hooks).
    #[cfg(feature = "test-hooks")]
    pub(crate) fn held_before(
        &self,
        before: Option<crate::sync::Before>,
    ) -> Option<crate::sync::Before> {
        let hold = Arc::clone(&self.0.sync_hold);
        Some(Arc::new(move || {
            if let Some(before) = &before {
                before();
            }
            hold.wait_while_held();
        }))
    }

    /// A sync thread's way to be asked for a checkpoint joins the drill's hold (test-hooks).
    #[cfg(feature = "test-hooks")]
    pub(crate) fn hold_asks(&self, asker: &super::hold::Asker) {
        self.0.sync_hold.register(asker);
    }

    /// A store NAME whose file is in FOLDER joins its disk (the folder's device id).
    pub fn join(&self, b: &saman::Blocking, folder: &Path, name: &str) -> Result<Member> {
        use std::os::unix::fs::MetadataExt;
        let dev = eitri::fs::metadata(b, folder).map_err(Error::Io)?.dev();
        self.join_device(dev, name)
    }

    /// A store NAME joins the disk DEVICE (the start of a disk starts the deadline thread, if none runs).
    pub fn join_device(&self, device: u64, name: &str) -> Result<Member> {
        let disk = {
            let mut disks = lock(&self.0.disks);
            match disks.get(&device).and_then(Known::upgrade) {
                Some(d) => d,
                None => {
                    let ticker = {
                        let mut t = lock(&self.0.ticker);
                        match t.upgrade() {
                            Some(t) => t,
                            None => {
                                let started = Ticker::start(self.0.clock.clone())?;
                                *t = Arc::downgrade(&started);
                                started
                            }
                        }
                    };
                    let disk = Disk::new(device, self.0.hold, ticker.clone());
                    ticker.add(Known::of(&disk));
                    disks.retain(|_, w| w.alive());
                    disks.insert(device, Known::of(&disk));
                    disk
                }
            }
        };
        Ok(disk.join(name))
    }
}
