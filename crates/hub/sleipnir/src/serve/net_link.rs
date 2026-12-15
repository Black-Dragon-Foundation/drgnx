//! `serve`'s side of the host's network facts (runner networking design §8): the watch of the kernel's announcements
//! ([`crate::linux::netwatch`]) started at the first hello. At each change the facts are read again on the watch's own
//! thread and go up as a `net-changed` frame, which the loop sends like any frame a thread made; there is no interval.

use super::Serve;
use std::io::Write;

/// The watch a `serve` holds: the kernel's route socket on Linux, nothing elsewhere (a Mac reports no interfaces).
#[cfg(target_os = "linux")]
pub(super) type NetHandle = Option<crate::linux::netwatch::NetWatch>;
#[cfg(not(target_os = "linux"))]
pub(super) type NetHandle = Option<()>;

impl<W: Write + 'static> Serve<W> {
    /// Starts the watch, once, when the loop has its events (a `serve` driven by hand has none and watches nothing).
    #[cfg(target_os = "linux")]
    pub(super) fn net_start(&mut self) {
        use crate::proto::Frame;
        if self.net_watch.is_some() {
            return;
        }
        let Some(events) = self.events.clone() else {
            return;
        };
        self.net_watch = crate::linux::netwatch::NetWatch::start("net-watch", move |b| {
            let net = crate::linux::netfacts::read(b, std::path::Path::new("/sys"));
            drop(events.send(super::Event::Telemetry(Frame::NetChanged { net })));
        });
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn net_start(&mut self) {}

    /// Ends the watch's thread and waits for it.
    #[cfg(target_os = "linux")]
    pub(super) fn net_stop(&mut self, b: &saman::Blocking) {
        if let Some(w) = self.net_watch.take() {
            w.stop(b);
        }
    }

    #[cfg(not(target_os = "linux"))]
    pub(super) fn net_stop(&mut self, _b: &saman::Blocking) {
        self.net_watch = None;
    }
}
