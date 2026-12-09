//! `serve`'s writes to the hub (serve frame loop design, item 1a): the loop puts each whole frame in a bounded queue,
//! and one writer thread drains it into the link. The loop never waits on the link: a pipe the hub does not read
//! fills the queue, and a full queue is a link fault (the loop ends; the attempts run on in their units), never a wait.
//! The pattern of `kall::outbox`.

use std::io::{self, Write};
use std::sync::mpsc;

/// How many frames the queue holds. A start value: the proof run measures it (the ledger says so).
pub const FRAMES: usize = 1024;

/// The loop's end of the queue: a [`Write`] whose each `write` is one whole frame ([`crate::proto::FrameWriter`]
/// writes a frame in one write).
pub struct Outbox {
    tx: mpsc::SyncSender<Vec<u8>>,
}

impl Write for Outbox {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        match self.tx.try_send(b.to_vec()) {
            Ok(()) => Ok(b.len()),
            Err(mpsc::TrySendError::Full(_)) => Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                format!("the link's write queue is full ({FRAMES} frames): the hub does not read"),
            )),
            Err(mpsc::TrySendError::Disconnected(_)) => Err(io::Error::new(
                io::ErrorKind::BrokenPipe,
                "the link's writer ended",
            )),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The writer thread over W, with a queue of FRAMES frames: the loop's end, and the thread (joined at the end of
/// `serve`: it writes out what is queued, or ends at the link's first write error).
pub fn start<W: Write + Send + 'static>(
    w: W,
    frames: usize,
) -> villa::Result<(Outbox, std::thread::JoinHandle<()>)> {
    let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(frames);
    let writer = saman::spawn_thread("serve-write", move |_b| {
        let mut w = w;
        for frame in rx {
            if let Err(e) = w.write_all(&frame).and_then(|()| w.flush()) {
                annall::eline!("sleipnir serve: the channel: {e}");
                return;
            }
        }
    })?;
    Ok((Outbox { tx }, writer))
}
