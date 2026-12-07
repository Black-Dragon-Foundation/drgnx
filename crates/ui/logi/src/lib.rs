//! logi, the editor's transient GPU path (docs/develop/render-plan.md, "The GPU").
//!
//! There is no device until the render plan first promotes a layer or runs an effect that needs one ([`Gpu::wake`]);
//! the device is made on the work pool, so a frame never waits for it, and until it is ready the CPU does the work. It
//! goes 2 s after the last GPU work ([`Gpu::tick`]). A device or driver failure turns the GPU off for the session,
//! with one notice.
//!
//! What it draws: quads with a radius (SDF coverage), and the backdrop blur with the CPU kernel's passes
//! (`glitnir::blur`), so a layer looks the same whichever unit drew it. Other primitives stay on the CPU.

use glitnir::prim::{Prim, Target};
use std::sync::Arc;
use std::time::Duration;

/// How long the device stays after the last GPU work.
pub const IDLE_DROP: Duration = Duration::from_secs(2);

/// The device's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum State {
    /// None made (or dropped after its idle time).
    Asleep,
    /// Being made on the work pool.
    Waking,
    Ready,
    /// A device or driver failure: no GPU for the session.
    Off {
        why: String,
    },
}

/// The transient device.
pub struct Gpu {
    pool: Arc<saman::Executor>,
    clock: Arc<dyn stund::Provider>,
    notices: Arc<tidindi::Notices>,
    state: State,
}

impl Gpu {
    /// No device yet: none is made until [`Gpu::wake`].
    pub fn new(
        pool: Arc<saman::Executor>,
        clock: Arc<dyn stund::Provider>,
        notices: Arc<tidindi::Notices>,
    ) -> Gpu {
        Gpu {
            pool,
            clock,
            notices,
            state: State::Asleep,
        }
    }

    /// Start making the device on the work pool (`PowerPreference::LowPower`); it never blocks. Nothing when one
    /// exists, is being made, or the GPU is off.
    pub fn wake(&mut self) {
        let _stub = (&self.pool, &self.clock, &self.notices);
    }

    /// The state now (a device that finished waking is `Ready`).
    pub fn state(&mut self) -> &State {
        &self.state
    }

    /// Whether the device is ready to draw.
    pub fn ready(&mut self) -> bool {
        false
    }

    /// Wait until the device being made is ready or failed, up to WITHIN (tests and the measured gates only).
    pub fn wait_ready(&mut self, within: Duration) -> bool {
        let _stub = within;
        false
    }

    /// Draw PRIMS into OUT (premultiplied ARGB, read back). The primitives the GPU does not draw are refused with
    /// `unsupported`: the caller draws the change on the CPU.
    pub fn raster(&mut self, prims: &[Prim], out: &mut Target) -> villa::Result<()> {
        let _stub = (prims, out);
        Ok(())
    }

    /// Blur REGION of SRC (premultiplied ARGB, `size`, `stride` words) with σ SIGMA device px, as
    /// `glitnir::blur::Backdrop` does; OUT gets the region's pixels, rows packed.
    pub fn blur(
        &mut self,
        src: &[u32],
        stride: usize,
        size: (i32, i32),
        region: glitnir::geom::Rect,
        sigma: f32,
        out: &mut [u32],
    ) -> villa::Result<()> {
        let _stub = (src, stride, size, region, sigma, out);
        Ok(())
    }

    /// Time passes: the device goes [`IDLE_DROP`] after its last work.
    pub fn tick(&mut self) {}

    /// Test hook: destroy the device as a driver reset would.
    #[doc(hidden)]
    pub fn lose_device(&mut self) {}
}
