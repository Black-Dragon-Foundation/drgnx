//! xdg-foreign: export a top-level window and hand out its handle (`zxdg_exported_v2`), cached per window until the
//! window goes.  The handle is asked for without a wait: a `sync` sent after the export says when the compositor has
//! answered.  Also the bounded wait of the activation token.

use crate::api::*;
use crate::wayland::{MainState, WaylandShell};
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use std::collections::HashMap;
use std::sync::atomic::Ordering;
use std::time::Duration;
use stund::Instant;
use wayland_client::protocol::wl_callback::{self, WlCallback};
use wayland_client::{Connection, Dispatch, QueueHandle, delegate_noop};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exported_v2::{self, ZxdgExportedV2};
use wayland_protocols::xdg::foreign::zv2::client::zxdg_exporter_v2::ZxdgExporterV2;

delegate_noop!(MainState: ZxdgExporterV2);

/// One window's export: the object, the handle once the compositor has sent it, and whether it has answered.
struct Export {
    object: ZxdgExportedV2,
    handle: Option<String>,
    answered: bool,
}

/// The user data of the `sync` sent after window `.0`'s export.
struct Answered(u64);

#[derive(Default)]
pub struct Foreign {
    pub exporter: Option<ZxdgExporterV2>,
    exports: HashMap<u64, Export>,
}

impl Foreign {
    pub fn forget(&mut self, id: u64) {
        if let Some(e) = self.exports.remove(&id) {
            e.object.destroy();
        }
    }

    /// A reconnect: the handles were the old compositor's; the next request exports the window again.
    pub fn reconnected(&mut self) {
        self.exports.clear();
    }
}

impl WaylandShell {
    /// What window `id` owns beside its surface (idle inhibitor, export, session entry) goes before the surface.
    pub(super) fn extras_forget(&mut self, id: u64) {
        self.main.idle.forget(id);
        self.main.foreign.forget(id);
        self.main.session.forget(id);
    }

    /// Run the main queue until `done` holds, `timeout_ms` passes (`Timeout`) or the display goes.  The reader's
    /// wake descriptor says when the main queue has something; queued input records are left alone.
    pub(super) fn wait_main(
        &mut self,
        timeout_ms: u32,
        mut done: impl FnMut(&MainState) -> bool,
    ) -> ShellResult {
        let deadline = Instant::now() + Duration::from_millis(timeout_ms.into());
        self.flush()?;
        loop {
            if self.shared.is_closed() {
                return Err(ShellError::Disconnected);
            }
            self.shared.main_pending.store(false, Ordering::Release);
            self.dispatch_main_queue()?;
            if done(&self.main) {
                return Ok(());
            }
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ShellError::Timeout);
            }
            if self.shared.main_pending.load(Ordering::Acquire) {
                continue;
            }
            let slice = left.min(Duration::from_millis(5));
            let t = Timespec {
                tv_sec: 0,
                tv_nsec: i64::from(slice.subsec_nanos()),
            };
            let wake = self.shared.wake.fd();
            let mut fds = [PollFd::new(&wake, PollFlags::IN)];
            let _timeout_or_interrupt = poll(&mut fds, Some(&t));
            // readable for queued records, not for us: do not spin
            if !self.shared.main_pending.load(Ordering::Acquire) {
                stund::sleep_blocking(Duration::from_millis(1));
            }
        }
    }

    /// The handle of window `id`'s export (made at the first call), without a wait: `None` until the compositor has
    /// answered.
    pub(super) fn export_impl(&mut self, id: WindowId) -> ShellResult<Option<String>> {
        let qh = self.main_queue.handle();
        let m = &mut self.main;
        let exporter = m.foreign.exporter.as_ref().ok_or(ShellError::Unsupported)?;
        if !m.windows.contains_key(&id) {
            return Err(ShellError::State);
        }
        if !m.foreign.exports.contains_key(&id) {
            let surface = m.surfaces.get(&id).ok_or(ShellError::State)?;
            let object = exporter.export_toplevel(surface, &qh, id);
            m.foreign.exports.insert(
                id,
                Export {
                    object,
                    handle: None,
                    answered: false,
                },
            );
            // the compositor answers in order: at the `done` of this, the handle has come or none will
            self.conn.display().sync(&qh, Answered(id));
            self.flush()?;
        }
        match self.main.foreign.exports.get(&id) {
            Some(Export {
                handle: Some(handle),
                ..
            }) => Ok(Some(handle.clone())),
            Some(e) if e.answered => Err(ShellError::Unsupported),
            _ => Ok(None),
        }
    }
}

impl Dispatch<WlCallback, Answered> for MainState {
    fn event(
        state: &mut Self,
        _: &WlCallback,
        event: wl_callback::Event,
        window: &Answered,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let wl_callback::Event::Done { .. } = event
            && let Some(e) = state.foreign.exports.get_mut(&window.0)
        {
            e.answered = true;
        }
    }
}

impl Dispatch<ZxdgExportedV2, u64> for MainState {
    fn event(
        state: &mut Self,
        _: &ZxdgExportedV2,
        event: zxdg_exported_v2::Event,
        id: &u64,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let zxdg_exported_v2::Event::Handle { handle } = event
            && let Some(e) = state.foreign.exports.get_mut(id)
        {
            e.handle = Some(handle);
        }
    }
}
