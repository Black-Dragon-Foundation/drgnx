//! logi, the editor's transient GPU path (docs/develop/render-plan.md, "The GPU").
//!
//! There is no device until the render plan first promotes a layer or runs an effect that needs one ([`Gpu::wake`]);
//! the device is made on the work pool, so a frame never waits for it, and until it is ready the CPU does the work. It
//! goes 2 s after the last GPU work ([`Gpu::tick`]). A device or driver failure turns the GPU off for the session,
//! with one notice.
//!
//! What it draws: quads with a radius (SDF coverage), and the backdrop blur with the CPU kernel's passes
//! (`glitnir::blur`), so a layer looks the same whichever unit drew it. Other primitives stay on the CPU.

mod blur;
mod device;
mod raster;

use device::Dev;
use glitnir::prim::{Prim, Target};
use std::sync::{Arc, mpsc};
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

/// The notice's key: the GPU is off at most once a session, and a second posting would update it in place.
const NOTICE_KEY: &str = "logi.gpu-off";

type Made = Result<Dev, String>;

/// A picture to read from: premultiplied ARGB pixels, `stride` words a row, `size` in pixels.
#[derive(Debug, Clone, Copy)]
pub struct Image<'a> {
    pub px: &'a [u32],
    pub stride: usize,
    pub size: (i32, i32),
}

/// F, with a panic out of wgpu (it treats some device losses as fatal) taken as the device's failure.
fn guarded(f: impl FnOnce() -> Result<(), String>) -> Result<(), String> {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(f))
        .unwrap_or_else(|_| Err("the driver lost the device".into()))
}

/// The transient device. Its one state is [`State`]; the device itself exists exactly while the state is `Ready`.
pub struct Gpu {
    pool: Arc<saman::Executor>,
    clock: Arc<dyn stund::Provider>,
    notices: Arc<tidindi::Notices>,
    state: State,
    /// The device, while `Ready`.
    dev: Option<Dev>,
    /// The device being made, while `Waking`: its task (dropping it cancels) and the answer's channel.
    making: Option<(saman::Task<()>, mpsc::Receiver<Made>)>,
    /// When the last GPU work ended (the clock's time): the drop is due [`IDLE_DROP`] after it.
    last_work: Duration,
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
            dev: None,
            making: None,
            last_work: Duration::ZERO,
        }
    }

    /// Start making the device on the work pool (`PowerPreference::LowPower`); it never blocks. Nothing when one
    /// exists, is being made, or the GPU is off.
    pub fn wake(&mut self) {
        if self.state != State::Asleep {
            return;
        }
        let (sent, answer) = mpsc::channel();
        let task = self.pool.spawn("logi:wake", async move {
            let made = saman::spawn_blocking("logi:device", |_b| Dev::make())
                .await
                .unwrap_or_else(|e| Err(e.to_string()));
            saman::delivered(sent.send(made), "the GPU's owner");
        });
        self.making = Some((task, answer));
        self.state = State::Waking;
    }

    /// The state now (a device that finished waking is `Ready`).
    pub fn state(&mut self, b: &saman::Blocking) -> &State {
        self.settle(b, None);
        &self.state
    }

    /// Whether the device is ready to draw.
    pub fn ready(&mut self, b: &saman::Blocking) -> bool {
        *self.state(b) == State::Ready
    }

    /// Wait until the device being made is ready or failed, up to WITHIN (tests and the measured gates only).
    pub fn wait_ready(&mut self, b: &saman::Blocking, within: Duration) -> bool {
        self.settle(b, Some(within));
        self.state == State::Ready
    }

    /// Take the answer of a device being made: at once, or waiting up to WITHIN.
    fn settle(&mut self, b: &saman::Blocking, within: Option<Duration>) {
        let Some((_, answer)) = &self.making else {
            return;
        };
        // the error is whether the maker is gone: a wait that ran out says only that it is not there yet
        let made = match within {
            None => answer
                .try_recv()
                .map_err(|e| e == std::sync::mpsc::TryRecvError::Disconnected),
            Some(d) => saman::recv_timeout(b, answer, d)
                .map_err(|e| e == std::sync::mpsc::RecvTimeoutError::Disconnected),
        };
        match made {
            Err(false) => {}
            Err(true) => {
                self.making = None;
                self.off("the thread that made the device ended without it".into());
            }
            Ok(Ok(dev)) => {
                self.making = None;
                self.dev = Some(dev);
                self.state = State::Ready;
                self.last_work = self.clock.now();
            }
            Ok(Err(why)) => {
                self.making = None;
                self.off(why);
            }
        }
    }

    /// A device or driver failure: no GPU for the session, said once.
    fn off(&mut self, why: String) {
        self.dev = None;
        if matches!(self.state, State::Off { .. }) {
            return;
        }
        self.notices.post(tidindi::Notice {
            source: "logi".into(),
            level: tidindi::Level::Warning,
            life: tidindi::Life::Session,
            title: "The GPU is off".into(),
            text: format!(
                "The graphics card failed ({why}). The editor draws on the processor until it restarts; wide blurs \
                 that cannot keep the frame rate are not drawn."
            ),
            key: Some(tidindi::DedupTag(NOTICE_KEY.into())),
            ..Default::default()
        });
        self.state = State::Off { why };
    }

    /// The ready device, or why there is none (`unavailable`: the caller draws on the CPU).
    fn dev(&mut self, b: &saman::Blocking) -> villa::Result<&Dev> {
        self.settle(b, None);
        match (&self.state, &self.dev) {
            (State::Ready, Some(d)) => Ok(d),
            (s, _) => {
                Err(villa::Error::unavailable("The GPU is not ready.")
                    .with_detail(format!("{s:?}")))
            }
        }
    }

    /// The end of a run on the device: its time is the last work; a failure turns the GPU off.
    fn ran(&mut self, r: Result<(), String>) -> villa::Result<()> {
        match r {
            Ok(()) => {
                self.last_work = self.clock.now();
                Ok(())
            }
            Err(why) => {
                self.off(why.clone());
                Err(villa::Error::unavailable("The GPU failed.").with_detail(why))
            }
        }
    }

    /// Draw PRIMS into OUT (premultiplied ARGB, read back). A list with primitives the GPU does not draw is
    /// `refused`: the caller draws the change on the CPU.
    pub fn raster(
        &mut self,
        b: &saman::Blocking,
        prims: &[Prim],
        out: &mut Target,
    ) -> villa::Result<()> {
        let Some(q) = raster::quads(prims) else {
            return Err(villa::Error::refused("The GPU draws quads only."));
        };
        let dev = self.dev(b)?;
        let r = guarded(|| raster::draw(dev, &q, out));
        self.ran(r)
    }

    /// Blur REGION of SRC (premultiplied ARGB) with σ SIGMA device px, as `glitnir::blur::Backdrop` does; OUT gets the
    /// region's pixels, rows packed.
    pub fn blur(
        &mut self,
        b: &saman::Blocking,
        src: Image<'_>,
        region: glitnir::geom::Rect,
        sigma: f32,
        out: &mut [u32],
    ) -> villa::Result<()> {
        let dev = self.dev(b)?;
        let Image { px, stride, size } = src;
        let r = guarded(|| blur::blur(dev, px, stride, size, region, sigma, out));
        self.ran(r)
    }

    /// How long until the device goes ([`IDLE_DROP`] after its last work), while one exists; `None` without a device: the
    /// drop's timer exists only while the device does.
    pub fn drop_due(&mut self, b: &saman::Blocking) -> Option<Duration> {
        self.settle(b, None);
        (self.state == State::Ready)
            .then(|| IDLE_DROP.saturating_sub(self.clock.now().saturating_sub(self.last_work)))
    }

    /// Time passes: the device goes [`IDLE_DROP`] after its last work.
    pub fn tick(&mut self, b: &saman::Blocking) {
        self.settle(b, None);
        if self.state == State::Ready
            && self.clock.now().saturating_sub(self.last_work) >= IDLE_DROP
        {
            self.dev = None;
            self.state = State::Asleep;
        }
    }

    /// Test hook: destroy the device as a driver reset would.
    #[doc(hidden)]
    pub fn lose_device(&mut self) {
        if let Some(d) = &self.dev {
            d.destroy();
        }
    }
}
