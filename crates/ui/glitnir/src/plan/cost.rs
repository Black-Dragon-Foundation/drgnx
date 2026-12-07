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
            a: 0.4,
            b: 300.0,
            c: 1.5,
            d: 1_500.0,
            u: 0.05,
            wake_cost: 30_000_000.0,
        }
    }
}

/// The stored form's keys, in order.
const KEYS: [&str; 6] = ["a", "b", "c", "d", "u", "wake_cost"];

impl CostModel {
    /// The CPU's cost of a change, ns.
    pub fn cpu(&self, damaged_px: u64, glyphs: u32, path_px: u64) -> f64 {
        self.a * damaged_px as f64 + self.b * f64::from(glyphs) + self.c * path_px as f64
    }

    /// The GPU's cost of a change, ns; `asleep` adds the wake.
    pub fn gpu(&self, upload_bytes: u64, prims: u32, asleep: bool) -> f64 {
        let wake = if asleep { self.wake_cost } else { 0.0 };
        wake + self.u * upload_bytes as f64 + self.d * f64::from(prims)
    }

    fn values(&self) -> [f64; 6] {
        [self.a, self.b, self.c, self.d, self.u, self.wake_cost]
    }

    /// The model as text, one `key = value` a line (the stored form).
    pub fn to_text(&self) -> String {
        KEYS.iter()
            .zip(self.values())
            .map(|(k, v)| format!("{k} = {v:?}\n"))
            .collect()
    }

    /// A model read from its stored form; `None` when a value is missing or not a positive number.
    pub fn from_text(text: &str) -> Option<CostModel> {
        let mut v = [None::<f64>; 6];
        for line in text.lines() {
            let Some((k, val)) = line.split_once('=') else {
                continue;
            };
            let Some(i) = KEYS.iter().position(|key| *key == k.trim()) else {
                continue;
            };
            v[i] = val
                .trim()
                .parse::<f64>()
                .ok()
                .filter(|x| x.is_finite() && *x > 0.0);
        }
        Some(CostModel {
            a: v[0]?,
            b: v[1]?,
            c: v[2]?,
            d: v[3]?,
            u: v[4]?,
            wake_cost: v[5]?,
        })
    }
}
