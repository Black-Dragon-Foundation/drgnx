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
        false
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
    dropped: u64,
    /// The pixels the last decision had to raster beyond its damage (a switch of unit to a stale buffer).
    redraw_px: BTreeMap<LayerId, u64>,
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
            dropped: 0,
            redraw_px: BTreeMap::new(),
        }
    }

    pub fn set_mode(&mut self, m: GpuMode) {
        self.mode = m;
    }

    pub fn set_device(&mut self, d: Device) {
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
        let _stub = (
            c,
            frame_budget,
            &self.clock,
            self.mode,
            self.device,
            self.on_battery,
            self.compositor_moves,
        );
        Unit::Gpu
    }

    /// U took TOOK: the model's estimate follows it (EWMA).
    pub fn observe(&mut self, u: Unit, took: Duration) {
        let _stub = (u, took);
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
        None
    }
}
