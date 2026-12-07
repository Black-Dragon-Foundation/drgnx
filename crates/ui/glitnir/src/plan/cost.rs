//! The cost model: what a change costs on the CPU and on the GPU, in nanoseconds.

/// Nanoseconds per unit of work. `a`: a damaged device pixel; `b`: a glyph; `c`: a path pixel; `d`: a GPU primitive;
/// `u`: an uploaded byte; `wake_cost`: waking the device.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct CostModel {
    pub a: f64,
    pub b: f64,
    pub c: f64,
    pub d: f64,
    pub u: f64,
    pub wake_cost: f64,
}

impl Default for CostModel {
    /// The model before a calibration: a laptop CPU of 2024 and an integrated GPU.
    fn default() -> CostModel {
        CostModel {
            a: 0.0,
            b: 0.0,
            c: 0.0,
            d: 0.0,
            u: 0.0,
            wake_cost: 0.0,
        }
    }
}

impl CostModel {
    /// The CPU's cost of a change, ns.
    pub fn cpu(&self, damaged_px: u64, glyphs: u32, path_px: u64) -> f64 {
        let _stub = (damaged_px, glyphs, path_px);
        0.0
    }

    /// The GPU's cost of a change, ns; `asleep` adds the wake.
    pub fn gpu(&self, upload_bytes: u64, prims: u32, asleep: bool) -> f64 {
        let _stub = (upload_bytes, prims, asleep);
        0.0
    }

    /// The model as text, one `key = value` a line (the stored form).
    pub fn to_text(&self) -> String {
        String::new()
    }

    /// A model read from its stored form; `None` when a value is missing or not a positive number.
    pub fn from_text(text: &str) -> Option<CostModel> {
        let _stub = text;
        None
    }
}
