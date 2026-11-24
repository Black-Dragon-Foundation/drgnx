//! The UI thread's state and its frames: events change the state ([`App::step`]), and a window whose state changed
//! gets one frame ([`App::commit`]) once the compositor has shown its last one. No I/O and no waits here: the run loop
//! (`run.rs`) feeds the events and presents the frames.

use crate::trace::{Trace, trace};
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerCommit, LayerId, LayerKind, LayerProps};
use kvardi::{Lp, Px, Scale};
use skel::event::{NHSHELL_STATE_SUSPENDED, Record, ShellEvent};
use std::collections::BTreeMap;

/// The root layer of every window.
pub const ROOT: LayerId = LayerId(0);

/// What an event did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Changed {
    /// Nothing that shows.
    Nothing,
    /// A window needs a new frame.
    Redraw,
    /// The last window closed, or the display went: the editor ends.
    Quit,
}

/// One window as the UI thread knows it.
#[derive(Debug)]
pub struct Win {
    /// Its size in logical pixels.
    pub size: (i32, i32),
    /// Its display's scale times 120.
    pub scale120: u32,
    /// Bumped at every scale change: a frame laid out at an older one is stale.
    pub scale_gen: u64,
    /// The configure the next frame acks.
    pub ack: Option<u32>,
    /// Hidden (minimised, or the compositor suspended it): no frame until it shows again.
    pub suspended: bool,
    /// What it shows changed since its last frame.
    pub dirty: bool,
    /// A frame is with the compositor and has not been shown yet.
    pub in_flight: bool,
    /// The compositor configured it: it may draw.
    pub configured: bool,
}

impl Win {
    /// Its size in device pixels.
    pub fn size_px(&self) -> (i32, i32) {
        let s = Scale {
            output: self.scale120 as f32 / 120.0,
            ..Scale::default()
        };
        let px = |l: i32| Lp(l as f32).to_px(&s).0;
        (px(self.size.0), px(self.size.1))
    }
}

/// The UI thread's state.
#[derive(Debug, Default)]
pub struct App {
    windows: BTreeMap<u64, Win>,
    /// Frames committed since the start.
    pub commits: u64,
    /// The first frame was shown.
    pub presented: bool,
}

impl App {
    pub fn new() -> App {
        App::default()
    }

    /// Window `id` was made, `size` logical pixels (until the compositor says otherwise) at scale `scale120`; it draws
    /// at its first configure.
    pub fn add_window(&mut self, id: u64, size: (i32, i32), scale120: u32) {
        self.windows.insert(
            id,
            Win {
                size,
                scale120: scale120.max(1),
                scale_gen: 0,
                ack: None,
                suspended: false,
                dirty: false,
                in_flight: false,
                configured: false,
            },
        );
    }

    pub fn window(&self, id: u64) -> Option<&Win> {
        self.windows.get(&id)
    }

    /// Take one event. No I/O, no waits.
    pub fn step(&mut self, ev: Record) -> villa::Result<Changed> {
        if matches!(ev.event, ShellEvent::Disconnected) {
            return Ok(Changed::Quit);
        }
        let Some(w) = self.windows.get_mut(&ev.window) else {
            return Ok(Changed::Nothing);
        };
        let redraw = match ev.event {
            ShellEvent::Configure(c) => {
                if c.w > 0 && c.h > 0 {
                    w.size = (c.w, c.h);
                }
                // a configure is acked by the frame drawn for it
                w.ack = Some(c.serial);
                w.configured = true;
                w.suspended = c.states & NHSHELL_STATE_SUSPENDED != 0;
                w.dirty = true;
                true
            }
            ShellEvent::Scale(s) if s.scale120 > 0 && s.scale120 != w.scale120 => {
                w.scale120 = s.scale120;
                w.scale_gen += 1;
                w.dirty = true;
                true
            }
            ShellEvent::FrameDone(_) => {
                w.in_flight = false;
                if !self.presented {
                    self.presented = true;
                    trace(Trace::FirstPresented);
                }
                w.dirty
            }
            ShellEvent::Close => {
                self.windows.remove(&ev.window);
                return Ok(if self.windows.is_empty() {
                    Changed::Quit
                } else {
                    Changed::Nothing
                });
            }
            _ => false,
        };
        Ok(if redraw {
            Changed::Redraw
        } else {
            Changed::Nothing
        })
    }

    /// The next window's frame, when a window changed, is configured and shown, and is not waiting for its last frame;
    /// `None`: nothing to draw. The root's damage is the whole window (a scene diff comes with the documents).
    pub fn commit(&mut self) -> Option<Frame> {
        let (&id, w) = self
            .windows
            .iter_mut()
            .find(|(_, w)| w.dirty && w.configured && !w.suspended && !w.in_flight)?;
        w.dirty = false;
        w.in_flight = true;
        let (dw, dh) = w.size_px();
        self.commits += 1;
        if self.commits == 1 {
            trace(Trace::FirstCommit);
        }
        Some(Frame {
            window: id,
            scale_gen: w.scale_gen,
            layers: vec![LayerCommit {
                id: ROOT,
                kind: LayerKind::Root,
                scene: None,
                damage: vec![Rect::new(Px(0), Px(0), Px(dw), Px(dh))],
                props: LayerProps::default(),
            }],
        })
    }

    /// Window `id`'s frame could not be shown (no buffer free): it is drawn again at the next chance.
    pub fn uncommitted(&mut self, id: u64) {
        if let Some(w) = self.windows.get_mut(&id) {
            w.dirty = true;
            w.in_flight = false;
        }
    }

    /// The configure the next frame of window `id` acks, taken.
    pub fn take_ack(&mut self, id: u64) -> Option<u32> {
        self.windows.get_mut(&id).and_then(|w| w.ack.take())
    }
}
