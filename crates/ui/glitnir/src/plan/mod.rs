//! The render plan: per layer and per frame, which unit brings a change to the screen (docs/develop/render-plan.md).
//!
//! - A change of a layer's properties only (a move, a crop, an opacity) is composed: by the OS compositor when it can
//!   move the layer, else by the GPU when it is awake, else by a CPU shift.
//! - Any other change costs `cpu = a·damaged_px + b·glyphs + c·path_px` on the CPU, and
//!   `gpu = (asleep ? wake_cost : 0) + upload_bytes·u + d·prims` on the GPU (a [`CostModel`], calibrated at the first
//!   start). The GPU takes it when an effect needs it (a blur wider than [`BLUR_GPU_RADIUS`] over more than 10 % of the
//!   layer), when the layer is promoted, or when `gpu < cpu` and `cpu` is over half the frame budget.
//! - A layer is promoted after 3 animated frames in a row and demoted after 500 ms without change
//!   ([`hysteresis`]); on battery the wake cost counts 4 times.
//! - An effect that cannot hold the frame rate on the unit at hand is not run: the change lands at once.

pub mod calibrate;
pub mod cost;
pub mod flash;
pub mod hysteresis;

use crate::layer::LayerId;
use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

pub use calibrate::calibrate;
pub use cost::CostModel;

/// A blur radius (device px) above which a blur is an effect for the GPU.
pub const BLUR_GPU_RADIUS: f32 = 8.0;

/// What a blur costs on the CPU per damaged pixel, in pixel writes: the 4 x 4 average, three box passes on each axis
/// and the bilinear sample, each a touch of every pixel, with the composite (`blur::Backdrop`).
const BLUR_CPU_PASSES: f64 = 12.0;

/// On battery a wake counts this many times.
const BATTERY_WAKE: f64 = 4.0;

/// How far one measurement moves the model (EWMA weight).
const EWMA: f64 = 0.1;

/// What brings a change to the screen.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Unit {
    /// The layer's properties change and nothing is rastered.
    Compose,
    Cpu,
    Gpu,
}

/// The `render.gpu` setting.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum GpuMode {
    /// The plan decides.
    #[default]
    Auto,
    /// The device is never used, nor woken.
    Never,
    /// Every rastered change goes to the GPU when it is ready.
    Always,
}

/// An effect a change runs: a blur of `radius` device px over `area` of the layer (0..1).
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Effect {
    pub radius: f32,
    pub area: f32,
}

impl Effect {
    /// Whether the effect needs the GPU: a blur wider than [`BLUR_GPU_RADIUS`] over more than 10 % of the layer.
    pub fn needs_gpu(&self) -> bool {
        self.radius > BLUR_GPU_RADIUS && self.area > 0.1
    }
}

/// One layer's change in a frame.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Change {
    pub layer: LayerId,
    /// Only the layer's position, crop or opacity changed.
    pub props_only: bool,
    pub damaged_px: u64,
    pub glyphs: u32,
    pub path_px: u64,
    pub prims: u32,
    pub effect: Option<Effect>,
    /// The layer animates this frame (a leg runs on it, or it changes every frame).
    pub animated: bool,
}

/// The device's state as the plan sees it.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct Device {
    /// A device exists and is ready.
    pub awake: bool,
    /// A device can be made (none failed this session, and the build has one).
    pub available: bool,
}

/// Per frame and per layer, the unit that brings each change to the screen.
pub struct Plan {
    model: CostModel,
    mode: GpuMode,
    device: Device,
    on_battery: bool,
    /// The OS compositor moves, crops and fades layers itself.
    compositor_moves: bool,
    layers: BTreeMap<LayerId, hysteresis::Layer>,
    clock: Arc<dyn stund::Provider>,
    wakes: u64,
    /// A wake was asked for and the device is not awake yet: no second request.
    asked: bool,
    dropped: u64,
    /// The pixels each layer's last decision had to raster beyond its damage.
    redraw_px: BTreeMap<LayerId, u64>,
    /// The last raster's unit and estimated cost (ns), for [`Plan::observe`].
    last: Option<(Unit, f64)>,
}

impl Plan {
    /// A plan with MODEL, reading time from CLOCK (promotion and demotion are in its time).
    pub fn new(model: CostModel, clock: Arc<dyn stund::Provider>) -> Plan {
        Plan {
            model,
            mode: GpuMode::Auto,
            device: Device::default(),
            on_battery: false,
            compositor_moves: false,
            layers: BTreeMap::new(),
            clock,
            wakes: 0,
            asked: false,
            dropped: 0,
            redraw_px: BTreeMap::new(),
            last: None,
        }
    }

    pub fn set_mode(&mut self, m: GpuMode) {
        self.mode = m;
    }

    /// The cost model is MODEL from the next decision on (the kept or calibrated one replaces the default).
    pub fn set_model(&mut self, model: CostModel) {
        self.model = model;
    }

    /// The device's state now. One that is awake (or cannot be made) ends a wake the plan asked for.
    pub fn set_device(&mut self, d: Device) {
        if d.awake || !d.available {
            self.asked = false;
        }
        self.device = d;
    }

    pub fn set_battery(&mut self, on: bool) {
        self.on_battery = on;
    }

    pub fn set_compositor_moves(&mut self, on: bool) {
        self.compositor_moves = on;
    }

    pub fn model(&self) -> &CostModel {
        &self.model
    }

    /// The unit for change C in a frame of FRAME_BUDGET.
    pub fn decide(&mut self, c: &Change, frame_budget: Duration) -> Unit {
        let now = self.clock.now();
        for l in self.layers.values_mut() {
            l.tick(now);
        }
        // a move, a crop or a fade: the compositor's, the awake GPU's, or a shift of the CPU buffer; never a raster
        if c.props_only {
            self.redraw_px.insert(c.layer, 0);
            self.last = None;
            return Unit::Compose;
        }
        let usable = self.mode != GpuMode::Never && self.device.available;
        let promoted = self
            .layers
            .entry(c.layer)
            .or_default()
            .change(now, c.animated && usable);
        let m = &self.model;
        let asleep = !self.device.awake;
        let wake = if self.on_battery {
            BATTERY_WAKE * m.wake_cost
        } else {
            m.wake_cost
        };
        let cpu = m.cpu(c.damaged_px, c.glyphs, c.path_px);
        let upload = c.damaged_px * 4;
        let gpu = if asleep { wake } else { 0.0 } + m.u * upload as f64 + m.d * f64::from(c.prims);
        let half = frame_budget.as_nanos() as f64 / 2.0;
        let effect_needs = c.effect.is_some_and(|e| e.needs_gpu());
        // only these wake the device (spec §14.4: it is made on the first promotion); the cost path takes a device
        // that is awake, since a wake helps no change already on its way (the CPU draws it meanwhile)
        let needs = usable && (self.mode == GpuMode::Always || effect_needs || promoted);
        let want = needs || (usable && gpu < cpu && cpu > half);
        let unit = if want && self.device.awake {
            Unit::Gpu
        } else {
            if needs && !self.asked {
                // the device is made on the work pool; until it is ready the CPU does the work
                self.wakes += 1;
                self.asked = true;
            }
            Unit::Cpu
        };
        if unit != Unit::Gpu
            && let Some(e) = c.effect
            && e.needs_gpu()
        {
            let effect =
                m.a * c.damaged_px as f64 * BLUR_CPU_PASSES * f64::from(e.area.clamp(0.0, 1.0));
            if cpu + effect > frame_budget.as_nanos() as f64 {
                // it cannot hold the rate here: the change lands at once, without the effect
                self.dropped += 1;
            }
        }
        // every GPU raster is read back into the layer's own buffer (logi), so the CPU's buffer is always current and
        // a change of unit rasters only the damage
        self.redraw_px.insert(c.layer, 0);
        self.last = Some(match unit {
            Unit::Gpu => (Unit::Gpu, gpu),
            _ => (Unit::Cpu, cpu),
        });
        unit
    }

    /// The last rastered change took TOOK on the unit it was given: the model's terms of that unit move toward it
    /// (an EWMA of the measured against the estimated cost).
    pub fn observe(&mut self, u: Unit, took: Duration) {
        let Some((unit, est)) = self.last.take() else {
            return;
        };
        if unit != u || est <= 0.0 {
            return;
        }
        let ratio = (took.as_nanos() as f64 / est).clamp(0.25, 4.0);
        let k = 1.0 - EWMA + EWMA * ratio;
        let m = &mut self.model;
        match u {
            Unit::Cpu => {
                m.a *= k;
                m.b *= k;
                m.c *= k;
            }
            Unit::Gpu => {
                m.d *= k;
                m.u *= k;
            }
            Unit::Compose => {}
        }
    }

    /// Whether layer L is promoted to the GPU.
    pub fn promoted(&self, l: LayerId) -> bool {
        self.layers.get(&l).is_some_and(|x| x.promoted)
    }

    /// How many times a decision asked for the device to wake.
    pub fn wakes(&self) -> u64 {
        self.wakes
    }

    /// How many effects were not run because they could not hold the frame rate.
    pub fn effects_dropped(&self) -> u64 {
        self.dropped
    }

    /// The pixels layer L's last decision rastered beyond its damage (0: the buffer of the unit it went to was current).
    pub fn redraw_px(&self, l: LayerId) -> u64 {
        self.redraw_px.get(&l).copied().unwrap_or(0)
    }

    /// When the plan next needs a frame without a change (a demotion due), else `None`: no timer runs while nothing
    /// animates.
    pub fn next_due(&self) -> Option<Duration> {
        let now = self.clock.now();
        self.layers
            .values()
            .filter_map(hysteresis::Layer::due)
            .min()
            .map(|at| at.saturating_sub(now))
    }
}
