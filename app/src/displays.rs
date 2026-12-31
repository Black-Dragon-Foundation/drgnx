//! The displays and each window's scale: which display a window is on, its scale and its zoom (docs/guide/zoom.md).
//!
//! `kvardi::Screens` is the one store of the displays, the zoom of the app, and each window's zoom per display and
//! preset; this module only feeds it the shell's records and keeps one durable `tafl` cell per window with the window's
//! [`Scale`]. It is that cell's only writer: the UI's documents read it, and a [`ScaleChange`] is the one way it moves.
//!
//! Wayland gives a window no position. The window's displays are the outputs it entered, and among them it is on the
//! one whose scale is the compositor's preferred scale for the window (the lowest id on a tie): that is the one that
//! holds most of it. Every state is keyed by the window's id; nothing here assumes one window.

use crate::zoom::ZoomAction;
use kvardi::{Display, DisplayId, Level, Rect, Scale, Screens, Window, clamp_level};
use skel::event::{OutputEv, Record, ShellEvent};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;
use tafl::{Engine, InstanceKey, Origin, SlabId, State};

/// The pane whose zoom a window's scale carries: the focused one (panes get their own with the documents).
pub const FOCUSED_PANE: &str = "focused";

/// The window preset whose zoom is remembered per display (one preset until the window presets come).
pub const PRESET: &str = "main";

/// A window's scale changed: lay it out again, and drop every frame made for an older `gen`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScaleChange {
    pub window: u64,
    /// Counts the window's scale changes, from 0 at its first scale.
    pub generation: u64,
    pub scale: Scale,
}

/// The real time, for those that only ask `now()` (the frame plan, the GPU). Its sleep never ends: a direct sleep on
/// the UI thread, which has no runtime, ends the editor. An engine whose clock cells must tick takes [`UiClock`].
pub(crate) struct Clock;

impl stund::Provider for Clock {
    fn sleep(
        &self,
        _: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        Box::pin(std::future::pending())
    }

    fn now(&self) -> Duration {
        stund::now()
    }
}

/// The clock of an engine that the UI thread drives. That thread has no runtime, so a sleep runs on the engine's
/// pool, and the thread only polls its end.
pub(crate) struct UiClock(pub saman::Handle);

impl stund::Provider for UiClock {
    fn sleep(
        &self,
        d: Duration,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send>> {
        let slept = self.0.spawn("app:ui-clock", stund::sleep(d));
        Box::pin(async move {
            if let Err(e) = slept.await {
                tracing::debug!("a clock's sleep ended early: {e}");
            }
        })
    }

    fn now(&self) -> Duration {
        stund::now()
    }
}

/// One window's scale state.
struct Slot {
    win: Window,
    /// The outputs the window entered (by id), in the order it entered them.
    entered: Vec<u32>,
    /// The compositor's preferred scale for the window, times 120.
    preferred120: u32,
    slab: SlabId,
    cell: State<Scale>,
    generation: u64,
}

/// The displays and every window's scale.
pub struct Displays {
    screens: Screens,
    engine: Engine,
    slots: BTreeMap<u64, Slot>,
}

fn display_id(o: &OutputEv) -> Option<DisplayId> {
    u32::try_from(o.id).ok().map(DisplayId)
}

/// The scale of window WIN: the model's zooms, with the compositor's own scale for the window, PREFERRED120 (times
/// 120), as the output's. A display's own record says only an integer on Wayland (1.25 is 2 there), and the shell draws
/// and measures the pointer at PREFERRED120.
fn scale_of(screens: &Screens, win: &Window, preferred120: u32) -> Scale {
    Scale {
        output: preferred120 as f32 / 120.0,
        ..screens.scale(win, Some(FOCUSED_PANE), None)
    }
}

impl Displays {
    pub fn new() -> villa::Result<Displays> {
        let pool = Arc::new(saman::Executor::new(1)?);
        let clock = Arc::new(UiClock(pool.handle()));
        Ok(Displays {
            screens: Screens::new(),
            engine: Engine::new(pool, clock),
            slots: BTreeMap::new(),
        })
    }

    /// Window ID exists, at the compositor's scale SCALE120 (times 120) until it says otherwise.
    pub fn add_window(&mut self, id: u64, scale120: u32) {
        let slab = self.engine.slab(InstanceKey {
            doc: Arc::from("window"),
            path: Arc::from([id as u32, (id >> 32) as u32].as_slice()),
        });
        let win = Window::new(PRESET, Rect::default());
        let preferred120 = scale120.max(1);
        let first = scale_of(&self.screens, &win, preferred120);
        let cell = self.engine.durable(slab, first);
        self.slots.insert(
            id,
            Slot {
                win,
                entered: Vec::new(),
                preferred120,
                slab,
                cell,
                generation: 0,
            },
        );
    }

    /// The window's scale (the cell's value).
    pub fn scale(&self, id: u64) -> Option<Scale> {
        self.slots.get(&id).map(|s| self.engine.peek(s.cell))
    }

    /// The window's scale cell: for the documents to read.
    pub fn cell(&self, id: u64) -> Option<State<Scale>> {
        self.slots.get(&id).map(|s| s.cell)
    }

    /// The count of the window's scale changes.
    pub fn generation(&self, id: u64) -> u64 {
        self.slots.get(&id).map_or(0, |s| s.generation)
    }

    /// How many times the window took another display's scale.
    pub fn layouts(&self, id: u64) -> Option<u32> {
        self.slots.get(&id).map(|s| s.win.layouts())
    }

    /// The reactive engine the cells live in.
    pub fn engine_mut(&mut self) -> &mut Engine {
        &mut self.engine
    }

    /// Take one shell record: the scale changes it made, per window.
    pub fn on_event(&mut self, rec: &Record) -> Vec<ScaleChange> {
        let id = rec.window;
        match rec.event {
            ShellEvent::OutputAdd(o) | ShellEvent::OutputChange(o) => {
                if let Some(d) = display_id(&o) {
                    let area = Rect::new(o.x, o.y, o.w, o.h);
                    self.screens.set_display(d, area, o.scale120 as f32 / 120.0);
                }
                self.refresh_all()
            }
            ShellEvent::OutputRemove(o) => {
                if let Some(d) = display_id(&o) {
                    self.screens.remove_display(d);
                    for s in self.slots.values_mut() {
                        s.entered.retain(|e| *e != d.0);
                    }
                }
                self.refresh_all()
            }
            ShellEvent::EnterOutput(o) => {
                if let (Some(d), Some(s)) = (display_id(&o), self.slots.get_mut(&id))
                    && !s.entered.contains(&d.0)
                {
                    s.entered.push(d.0);
                }
                self.refresh(id).into_iter().collect()
            }
            ShellEvent::LeaveOutput(o) => {
                if let (Some(d), Some(s)) = (display_id(&o), self.slots.get_mut(&id)) {
                    s.entered.retain(|e| *e != d.0);
                }
                self.refresh(id).into_iter().collect()
            }
            ShellEvent::Scale(sc) if sc.scale120 > 0 => {
                if let Some(s) = self.slots.get_mut(&id) {
                    s.preferred120 = sc.scale120;
                }
                self.refresh(id).into_iter().collect()
            }
            ShellEvent::Close => {
                if let Some(s) = self.slots.remove(&id) {
                    self.engine.drop_slab(s.slab);
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    /// One zoom step (or a reset) of WINDOW's level. The app level is not here: the setting `ui.zoom` owns it
    /// ([`Displays::set_app_zoom`]).
    pub fn zoom(&mut self, window: u64, a: ZoomAction) -> Vec<ScaleChange> {
        let Some(slot) = self.slots.get_mut(&window) else {
            return Vec::new();
        };
        let cur = scale_of(&self.screens, &slot.win, slot.preferred120);
        match a.level {
            Level::App => {
                let new = a.next(cur.app);
                return self.set_app_zoom(new);
            }
            Level::Window => {
                let new = a.next(cur.window);
                self.screens.set_window_zoom(&slot.win, new);
            }
            Level::Pane => {
                let new = a.next(cur.pane);
                slot.win.set_pane_zoom(FOCUSED_PANE, new);
            }
            // a panel has no name until the UI has panels
            Level::Panel => return Vec::new(),
        }
        self.refresh(window).into_iter().collect()
    }

    /// Window ID's zoom is Z (clamped to what a window may have): what it had in the last run.
    pub(crate) fn set_window_zoom(&mut self, id: u64, z: f32) {
        if let Some(slot) = self.slots.get(&id) {
            self.screens
                .set_window_zoom(&slot.win, clamp_level(Level::Window, z));
            self.refresh(id);
        }
    }

    /// The app's zoom is Z (clamped to 100 % to 200 %): every window takes it.
    pub fn set_app_zoom(&mut self, z: f32) -> Vec<ScaleChange> {
        self.screens.set_app_zoom(clamp_level(Level::App, z));
        self.refresh_all()
    }

    fn refresh_all(&mut self) -> Vec<ScaleChange> {
        let ids: Vec<u64> = self.slots.keys().copied().collect();
        ids.into_iter().filter_map(|id| self.refresh(id)).collect()
    }

    /// Window ID takes the display it is on, and its scale is written when it differs from the cell's.
    fn refresh(&mut self, id: u64) -> Option<ScaleChange> {
        let slot = self.slots.get_mut(&id)?;
        let preferred = slot.preferred120;
        let known: Vec<Display> = slot
            .entered
            .iter()
            .filter_map(|d| self.screens.display(DisplayId(*d)).copied())
            .collect();
        let pick = known
            .iter()
            .filter(|d| (d.output * 120.0).round() as u32 == preferred)
            .min_by_key(|d| d.id)
            .or_else(|| known.iter().min_by_key(|d| d.id))
            .copied();
        if let Some(d) = pick {
            self.screens.place(&mut slot.win, d.area);
        }
        let now = scale_of(&self.screens, &slot.win, preferred);
        if self.engine.peek(slot.cell) == now {
            return None;
        }
        slot.generation += 1;
        let cell = slot.cell;
        self.engine.write(Origin::Model, |w| cell.set(w, now));
        Some(ScaleChange {
            window: id,
            generation: slot.generation,
            scale: now,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::task::{Context, Waker};

    /// The thread that draws has no runtime: the sleep of its clock must be polled there without one.
    #[test]
    fn the_sleep_of_a_ui_clock_is_polled_on_a_thread_with_no_runtime() {
        let pool = saman::Executor::new(1).expect("a pool");
        let clock = UiClock(pool.handle());
        let mut sleep = stund::Provider::sleep(&clock, Duration::from_secs(3600));
        assert!(
            saman::Handle::current().is_err(),
            "this thread has a runtime"
        );
        let cx = &mut Context::from_waker(Waker::noop());
        assert!(sleep.as_mut().poll(cx).is_pending());
    }
}
