//! The UI thread's state and its frames: events change the state ([`App::step`]), and a window whose state changed
//! gets one frame ([`App::commit`]) once the compositor has shown its last one. No I/O and no waits here: the run loop
//! (`run.rs`) feeds the events and presents the frames.

use crate::displays::{Displays, ScaleChange};
use crate::fonts;
use crate::trace::{Trace, trace};
use crate::zoom::{self, SETTING};
use glitnir::geom::Rect;
use glitnir::layer::{Frame, LayerCommit, LayerId, LayerKind, LayerProps};
use kvardi::{Level, Lp, Px, Scale};
use skel::event::{NHSHELL_STATE_SUSPENDED, Record, ShellEvent};
use skipan::Settings;
use std::collections::BTreeMap;
use std::sync::mpsc::Receiver;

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
    /// Its size in device pixels at its display's scale OUTPUT (the window's zoom changes the layout, not the buffer).
    pub fn size_px(&self, output: f32) -> (i32, i32) {
        let s = Scale {
            output,
            ..Scale::default()
        };
        let px = |l: i32| Lp(l as f32).to_px(&s).0;
        (px(self.size.0), px(self.size.1))
    }
}

/// The UI thread's state.
pub struct App {
    windows: BTreeMap<u64, Win>,
    /// Frames committed since the start.
    pub commits: u64,
    /// The first frame was shown.
    pub presented: bool,
    /// The displays and each window's scale: the one writer of the windows' scale cells.
    displays: Displays,
    /// The settings the app reads: `ui.zoom` is the app's zoom.
    settings: Settings,
    /// What changed in the settings since the last [`App::poll_settings`].
    changes: Receiver<skipan::Changed>,
    /// The commands the app runs for a key or the palette.
    registry: bod::Registry,
    /// The fonts of the `font.*` settings: a change of one is a new generation.
    fonts: stafr::Fonts,
}

impl App {
    pub fn new() -> villa::Result<App> {
        let settings = Settings::new();
        zoom::define(&settings)?;
        fonts::define(&settings)?;
        let fonts = stafr::Fonts::open(&fonts::read(&settings)?)?;
        let changes = settings.watch();
        Ok(App {
            windows: BTreeMap::new(),
            commits: 0,
            presented: false,
            displays: Displays::new()?,
            settings,
            changes,
            registry: bod::Registry::linked()?,
            fonts,
        })
    }

    /// The fonts (read only: `poll_settings` is their one writer).
    pub fn fonts(&self) -> &stafr::Fonts {
        &self.fonts
    }

    /// The displays and the windows' scales (read only: the app's `step` is their one writer).
    pub fn displays(&self) -> &Displays {
        &self.displays
    }

    /// The settings (`ui.zoom`).
    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    /// Window ID's size in device pixels, at the scale of its display.
    pub fn size_px(&self, id: u64) -> Option<(i32, i32)> {
        let w = self.windows.get(&id)?;
        Some(w.size_px(self.displays.scale(id).map_or(1.0, |s| s.output)))
    }

    /// Mark the windows whose scale changed as needing a frame.
    fn scaled(&mut self, changes: &[ScaleChange]) -> Changed {
        let mut out = Changed::Nothing;
        for c in changes {
            if let Some(w) = self.windows.get_mut(&c.window) {
                trace(Trace::Scaled);
                w.dirty = true;
                out = Changed::Redraw;
            }
        }
        out
    }

    /// Run the zoom command CMD (`zoom.pane-in`, …) for WINDOW. The app level is the setting `ui.zoom`: the command
    /// writes its override, and the watch applies it at once, so the setting stays the one owner.
    pub fn command(&mut self, window: u64, cmd: &str) -> villa::Result<Changed> {
        let a = zoom::run(&self.registry, cmd)?;
        if a.level == Level::App {
            let cur: f64 = self.settings.get(SETTING)?;
            let new = f64::from(a.next(cur as f32));
            self.settings
                .set_override(SETTING, serde_json::json!(new), None, "zoom command")?;
            return self.poll_settings();
        }
        let changes = self.displays.zoom(window, a);
        Ok(self.scaled(&changes))
    }

    /// Take the settings' changes: a new `ui.zoom` is every window's new app zoom, with one layout.
    pub fn poll_settings(&mut self) -> villa::Result<Changed> {
        let (mut zoomed, mut font_changed) = (false, false);
        for c in self.changes.try_iter() {
            zoomed |= c.key == SETTING;
            font_changed |= c.key.starts_with(fonts::PREFIX);
        }
        let mut out = Changed::Nothing;
        if zoomed {
            let z: f64 = self.settings.get(SETTING)?;
            let changes = self.displays.set_app_zoom(z as f32);
            out = self.scaled(&changes);
        }
        if font_changed {
            // other fonts are a new generation: every window lays out and draws again
            let before = self.fonts.generation();
            if self.fonts.apply(&fonts::read(&self.settings)?) != before {
                for w in self.windows.values_mut() {
                    w.dirty = true;
                }
                out = Changed::Redraw;
            }
        }
        Ok(out)
    }

    /// Window `id` was made, `size` logical pixels (until the compositor says otherwise) at scale `scale120`; it draws
    /// at its first configure.
    pub fn add_window(&mut self, id: u64, size: (i32, i32), scale120: u32) {
        self.displays.add_window(id, scale120);
        self.windows.insert(
            id,
            Win {
                size,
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
        // outputs are no window's: the displays hear every record
        let changes = self.displays.on_event(&ev);
        let scaled = self.scaled(&changes);
        let Some(w) = self.windows.get_mut(&ev.window) else {
            return Ok(scaled);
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
                    scaled
                });
            }
            _ => false,
        };
        Ok(if redraw || scaled == Changed::Redraw {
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
        let (dw, dh) = w.size_px(self.displays.scale(id).map_or(1.0, |s| s.output));
        self.commits += 1;
        if self.commits == 1 {
            trace(Trace::FirstCommit);
        }
        Some(Frame {
            window: id,
            scale_gen: self.displays.generation(id),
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
