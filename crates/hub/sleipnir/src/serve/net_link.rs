//! `serve`'s side of the host's network facts (runner networking design §8): the watch of the kernel's announcements
//! ([`crate::platform::watch_net`]) started at the first hello. At each change the facts are read again on the watch's own
//! thread and go up as a `net-changed` frame, which the loop sends like any frame a thread made; there is no interval.

use super::Serve;
use std::io::Write;

/// The watch a `serve` holds: the kernel's route socket on Linux, nothing elsewhere (a Mac reports no interfaces).
pub(super) type NetHandle = Option<crate::platform::NetWatch>;

impl<W: Write + 'static> Serve<W> {
    /// Starts the watch, once, when the loop has its events (a `serve` driven by hand has none and watches nothing).
    pub(super) fn net_start(&mut self) {
        use crate::proto::Frame;
        if self.net_watch.is_some() {
            return;
        }
        let Some(events) = self.events.clone() else {
            return;
        };
        self.net_watch = crate::platform::watch_net("net-watch", move |_b, net| {
            drop(events.send(super::Event::Telemetry(Frame::NetChanged { net })));
        });
    }

    /// Ends the watch's thread and waits for it.
    pub(super) fn net_stop(&mut self, b: &saman::Blocking) {
        if let Some(w) = self.net_watch.take() {
            w.stop(b);
        }
    }
}
